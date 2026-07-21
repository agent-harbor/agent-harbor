// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `timeseries`: appended points are isolated to the plugin's namespace and query
//! correctly with rollup across session/project/global; host-owned retention
//! evicts old points (Plugin-Framework.md §"Host Capabilities").

mod common;

use ah_plugin_protocol::capabilities::{CallContext, CapabilityBroker, CapabilityError, TenantId};
use ah_plugin_protocol::messages::{
    TimeseriesAppendParams, TimeseriesPoint, TimeseriesQueryParams,
};
use ah_plugin_protocol::timeseries::TimeseriesStore;
use serde_json::{Map, json};

fn point(session: &str, project: &str, value: f64, ts: u64) -> TimeseriesPoint {
    let mut labels = Map::new();
    labels.insert("session".into(), json!(session));
    labels.insert("project".into(), json!(project));
    TimeseriesPoint {
        labels,
        value,
        unit: Some("s".into()),
        ts,
        extra: Default::default(),
    }
}

fn query(series: &str, scope: &str, id: Option<&str>, rollup: &str) -> TimeseriesQueryParams {
    TimeseriesQueryParams {
        series: series.into(),
        scope: scope.into(),
        id: id.map(str::to_string),
        from: None,
        to: None,
        rollup: Some(rollup.into()),
        extra: Default::default(),
    }
}

#[test]
fn test_timeseries_namespaced_append_and_query() {
    let tenant = TenantId::new("t1");
    let mut broker = CapabilityBroker::new();
    broker.install_from_manifest(tenant.clone(), "repo-stats", &json!({ "timeseries": true }));
    broker.install_from_manifest(tenant.clone(), "other", &json!({ "timeseries": true }));
    broker.install_from_manifest(tenant.clone(), "ungranted", &json!({}));

    let mut store = TimeseriesStore::new();
    let repo_ctx = CallContext::new(tenant.clone(), "repo-stats");
    let other_ctx = CallContext::new(tenant.clone(), "other");

    // repo-stats appends points across two sessions in two projects.
    store
        .append(
            &broker,
            &repo_ctx,
            &TimeseriesAppendParams {
                series: "ci_time".into(),
                points: vec![
                    point("s1", "core", 10.0, 100),
                    point("s2", "core", 20.0, 200),
                    point("s3", "webui", 30.0, 300),
                ],
                extra: Default::default(),
            },
        )
        .expect("repo-stats append");

    // A DIFFERENT plugin appends to a same-named series in its OWN namespace.
    store
        .append(
            &broker,
            &other_ctx,
            &TimeseriesAppendParams {
                series: "ci_time".into(),
                points: vec![point("s9", "core", 999.0, 150)],
                extra: Default::default(),
            },
        )
        .expect("other append");

    // --- Namespace isolation: repo-stats never sees `other`'s 999.0 point. ---
    let global = store
        .query(&broker, &repo_ctx, &query("ci_time", "global", None, "sum"))
        .expect("global");
    assert_eq!(global.points.len(), 3);
    assert_eq!(global.aggregate, 60.0); // 10+20+30, NOT 999
    assert!(global.points.iter().all(|p| p.value != 999.0));

    // `other` sees only its own single point.
    let other_global = store
        .query(
            &broker,
            &other_ctx,
            &query("ci_time", "global", None, "sum"),
        )
        .expect("other global");
    assert_eq!(other_global.points.len(), 1);
    assert_eq!(other_global.aggregate, 999.0);

    // --- Rollup across tiers. ---
    // project=core: s1 + s2 = 30
    let core = store
        .query(
            &broker,
            &repo_ctx,
            &query("ci_time", "project", Some("core"), "sum"),
        )
        .expect("core");
    assert_eq!(core.aggregate, 30.0);
    assert_eq!(core.points.len(), 2);
    // project=webui: s3 = 30
    let webui = store
        .query(
            &broker,
            &repo_ctx,
            &query("ci_time", "project", Some("webui"), "sum"),
        )
        .expect("webui");
    assert_eq!(webui.aggregate, 30.0);
    // session=s2 : just 20
    let s2 = store
        .query(
            &broker,
            &repo_ctx,
            &query("ci_time", "session", Some("s2"), "sum"),
        )
        .expect("s2");
    assert_eq!(s2.aggregate, 20.0);
    assert_eq!(s2.points.len(), 1);
    // avg rollup at global = (10+20+30)/3 = 20
    let avg = store
        .query(&broker, &repo_ctx, &query("ci_time", "global", None, "avg"))
        .expect("avg");
    assert_eq!(avg.aggregate, 20.0);

    // --- Ungranted plugin cannot append or query. ---
    let bad_ctx = CallContext::new(tenant.clone(), "ungranted");
    assert!(matches!(
        store.append(
            &broker,
            &bad_ctx,
            &TimeseriesAppendParams {
                series: "ci_time".into(),
                points: vec![],
                extra: Default::default()
            },
        ),
        Err(CapabilityError::NotGranted { .. })
    ));
    assert!(
        store
            .query(&broker, &bad_ctx, &query("ci_time", "global", None, "sum"))
            .is_err()
    );

    // --- Host-owned retention evicts points older than the cutoff. ---
    let evicted = store.apply_retention(200); // drop ts < 200
    assert_eq!(evicted, 2, "repo-stats ts=100 and other ts=150 are evicted");
    let after = store
        .query(&broker, &repo_ctx, &query("ci_time", "global", None, "sum"))
        .expect("after retention");
    assert_eq!(after.points.len(), 2); // ts=200, ts=300 remain
    assert_eq!(after.aggregate, 50.0);
}
