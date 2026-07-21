// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! T1 — data-processing golden. A fixed recorded-event corpus (generated from a
//! small seed) is replayed through the `ah-analytics` pipeline into a golden
//! `AnalyticsRollup` and a golden `data/sample` stream. This proves analytics
//! data is processed correctly **independent of any UI** (Plugin-Framework.md
//! §"Testing Strategy" T1).

mod common;

use ah_plugin_protocol::capabilities::{CallContext, CapabilityBroker, TenantId};
use ah_plugin_protocol::host_data::{AnalyticsRollup, TenantAnalytics};
use ah_plugin_protocol::messages::DataSubscribeParams;
use serde_json::json;

#[test]
fn test_analytics_rollup_golden_from_recorded_events() {
    // 1. Generate the corpus from the fixed seed and process it into a rolled-up
    //    store. Determinism is guaranteed by the seeded generator + fixed clock.
    let store = common::build_rolled_store(common::GOLDEN_SEED);

    // 2. The golden AnalyticsRollup — the byte-exact "analytics processed
    //    correctly" proof, decoupled from any renderer.
    let rollup = AnalyticsRollup::from_store(&store);
    let rollup_json = serde_json::to_value(&rollup).expect("serialize rollup");
    common::assert_golden_json("rollup", &rollup_json);

    // Regenerating from the same seed must yield the identical rollup (no hidden
    // nondeterminism in the pipeline).
    let store2 = common::build_rolled_store(common::GOLDEN_SEED);
    assert_eq!(rollup, AnalyticsRollup::from_store(&store2));

    // 3. The golden data/sample stream: a global-scope subscription over the
    //    time-series metrics, as a plugin would receive it. Confined to the
    //    viewer's tenant via the capability broker + tenant-partitioned substrate.
    let tenant = TenantId::new("tenant-golden");
    let mut broker = CapabilityBroker::new();
    broker.install_from_manifest(tenant.clone(), "repo-stats", &json!({ "data": ["read"] }));
    let mut analytics = TenantAnalytics::new();
    analytics.insert(tenant.clone(), store);

    let ctx = CallContext::new(tenant, "repo-stats");
    let sample = analytics
        .subscribe(
            &broker,
            &ctx,
            &DataSubscribeParams {
                contribution_id: "repo-stats:overview".into(),
                scope: "global".into(),
                id: None,
                metrics: vec![
                    "context_occupancy".into(),
                    "turn_ms".into(),
                    "idle_ms".into(),
                ],
                from: None,
                to: None,
                extra: Default::default(),
            },
        )
        .expect("subscribe within grant");
    let sample_json = serde_json::to_value(&sample).expect("serialize data/sample");
    common::assert_golden_json("data_sample_stream", &sample_json);

    // The stream must actually carry data (a golden that pins "empty" would be a
    // false proof).
    assert!(
        !sample.samples.is_empty(),
        "expected a non-empty data/sample stream"
    );
}
