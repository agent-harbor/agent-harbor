// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Phase E.2 verification tests: AMPA v1.1 manifest
//! `required_executor_features` wired into the
//! [`ExecutorPlacementMatcher`] from Phase B M8.f.
//!
//! Per `specs/Public/AMPA-v1.1.milestones.org` § E.2, this file pins
//! four verification entries:
//!
//! * `placement_rejects_executor_missing_required_feature`
//! * `placement_accepts_executor_with_required_features`
//! * `placement_rejects_on_attribute_constraint_failure`
//! * `explain_unmet_constraints_structured_report`
//!
//! The tests build a fresh on-disk SQLite database per test
//! (tempfile pattern, no `:memory:`) and exercise the matcher via
//! the typed [`SessionPlacementRequest`] entry point so the
//! request shape that the install-time placement service uses is
//! covered end-to-end.

use std::collections::BTreeMap;

use ah_domain_types::executor_features::{
    AttributeConstraint, FeatureDescriptor, FeatureHealth, FeatureName, FeatureScope,
    RequiredFeature,
};
use ah_local_db::placement::{
    ExecutorPlacementMatcher, PlacementError, SessionPlacementRequest, UnmetConstraintKind,
};
use ah_local_db::{Database, ExecutorFeaturesStore, PoolConfig};
use semver::VersionReq;
use serde_json::json;
use tempfile::TempDir;

/// Open a fresh on-disk SQLite database per test.  The returned
/// `TempDir` outlives the database so the file is cleaned up at the
/// end of the test.
async fn fresh_db() -> (Database, TempDir) {
    let dir = tempfile::tempdir().expect("create tempdir");
    let path = dir.path().join("placement_e2.sqlite");
    let url = format!("sqlite:{}", path.display());
    let db = Database::open(&url, &PoolConfig::default())
        .await
        .expect("open sqlite database");
    (db, dir)
}

fn descriptor(
    name: &str,
    version: &str,
    attrs: Vec<(&str, serde_json::Value)>,
    scope: FeatureScope,
    health: FeatureHealth,
) -> FeatureDescriptor {
    let mut bag = BTreeMap::new();
    for (k, v) in attrs {
        bag.insert(k.to_string(), v);
    }
    FeatureDescriptor {
        name: FeatureName::new(name).expect("valid feature name"),
        version: version.to_string(),
        attributes: bag,
        scope,
        health,
    }
}

fn required(name: &str, version_req: &str) -> RequiredFeature {
    RequiredFeature {
        name: FeatureName::new(name).expect("valid feature name"),
        version_req: VersionReq::parse(version_req).expect("valid version req"),
        attribute_constraints: vec![],
        scope_required: None,
    }
}

/// Verification entry `placement_rejects_executor_missing_required_feature`:
///
/// A [`SessionPlacementRequest`] requiring `browser.automation@>=1.0`
/// against an executor advertising only `os.linux` + `vm.kvm` fails
/// with [`PlacementError::NoMatchingExecutor`]; the unmet list
/// includes `browser.automation` with the "no advertised feature
/// with this name" reason.  This is the spec's `NotAdvertised` path
/// — proves the matcher refuses placement when no executor advertises
/// the required feature.
#[tokio::test]
async fn placement_rejects_executor_missing_required_feature() {
    let (db, _dir) = fresh_db().await;
    let store = ExecutorFeaturesStore::new(db.pool());

    store
        .replace_features(
            "executor-no-browser",
            &[
                descriptor(
                    "os.linux",
                    "1.0.0",
                    vec![],
                    FeatureScope::SystemWide,
                    FeatureHealth::Available,
                ),
                descriptor(
                    "vm.kvm",
                    "1.0.0",
                    vec![],
                    FeatureScope::SystemWide,
                    FeatureHealth::Available,
                ),
            ],
        )
        .await
        .expect("replace features");

    let matcher = ExecutorPlacementMatcher::new(db.pool());
    let request = SessionPlacementRequest::new(vec![required("browser.automation", ">=1.0")]);

    let err = matcher
        .find_candidates_for_request(&request)
        .await
        .expect_err("no executor advertises browser.automation");

    match err {
        PlacementError::NoMatchingExecutor { unmet } => {
            assert_eq!(unmet.len(), 1, "single unmet entry");
            assert_eq!(unmet[0].name.as_str(), "browser.automation");
            assert!(
                unmet[0].reason.contains("no advertised feature"),
                "expected NotAdvertised-style reason, got {:?}",
                unmet[0].reason
            );
        }
        other => panic!("unexpected error: {:?}", other),
    }

    // The typed diagnostic surface confirms the kind discriminant.
    let report = matcher.explain_unmet_constraints(&request).await.expect("typed report builds");
    let exec_report = report
        .executors
        .iter()
        .find(|e| e.executor_id == "executor-no-browser")
        .expect("executor present");
    assert_eq!(exec_report.unmet.len(), 1);
    assert!(matches!(
        exec_report.unmet[0].kind,
        UnmetConstraintKind::NotAdvertised
    ));
    assert!(
        report.placement_would_fail(),
        "report reports the placement would fail"
    );
}

/// Verification entry `placement_accepts_executor_with_required_features`:
///
/// The same request against an executor advertising
/// `browser.automation@1.5.0` succeeds.  Proves the typed
/// [`SessionPlacementRequest`] entry point flows through the matcher
/// and emits a [`PlacementCandidate`] for the satisfying executor.
#[tokio::test]
async fn placement_accepts_executor_with_required_features() {
    let (db, _dir) = fresh_db().await;
    let store = ExecutorFeaturesStore::new(db.pool());

    store
        .replace_features(
            "executor-with-browser",
            &[descriptor(
                "browser.automation",
                "1.5.0",
                vec![],
                FeatureScope::SystemWide,
                FeatureHealth::Available,
            )],
        )
        .await
        .expect("replace features");

    let matcher = ExecutorPlacementMatcher::new(db.pool());
    let request = SessionPlacementRequest::new(vec![required("browser.automation", ">=1.0")]);

    let candidates = matcher
        .find_candidates_for_request(&request)
        .await
        .expect("at least one candidate");
    assert_eq!(candidates.len(), 1, "single satisfying candidate");
    assert_eq!(candidates[0].executor_id, "executor-with-browser");

    // The typed report confirms the executor has zero unmet
    // constraints (it's a viable candidate).
    let report = matcher.explain_unmet_constraints(&request).await.expect("typed report builds");
    assert_eq!(report.viable_executor_ids(), vec!["executor-with-browser"]);
    assert!(!report.placement_would_fail());
}

/// Verification entry `placement_rejects_on_attribute_constraint_failure`:
///
/// A request requiring `Contains{engines, chromium}` against an
/// executor advertising `browser.automation` with `engines =
/// ["firefox"]` fails with `NoMatchingExecutor` + an
/// `AttributeConstraintFailed` typed kind.
#[tokio::test]
async fn placement_rejects_on_attribute_constraint_failure() {
    let (db, _dir) = fresh_db().await;
    let store = ExecutorFeaturesStore::new(db.pool());

    store
        .replace_features(
            "executor-firefox-only",
            &[descriptor(
                "browser.automation",
                "1.5.0",
                vec![("engines", json!(["firefox"]))],
                FeatureScope::SystemWide,
                FeatureHealth::Available,
            )],
        )
        .await
        .expect("replace features");

    let matcher = ExecutorPlacementMatcher::new(db.pool());
    let mut req = required("browser.automation", ">=1.0");
    req.attribute_constraints.push(AttributeConstraint::Contains {
        key: "engines".to_string(),
        value: json!("chromium"),
    });
    let request = SessionPlacementRequest::new(vec![req]);

    let err = matcher
        .find_candidates_for_request(&request)
        .await
        .expect_err("attribute constraint should fail");

    match err {
        PlacementError::NoMatchingExecutor { unmet } => {
            assert_eq!(unmet.len(), 1);
            assert_eq!(unmet[0].name.as_str(), "browser.automation");
            assert!(
                unmet[0].reason.contains("attribute mismatch")
                    && unmet[0].reason.contains("engines"),
                "expected attribute-mismatch reason on 'engines', got {:?}",
                unmet[0].reason
            );
        }
        other => panic!("unexpected error: {:?}", other),
    }

    // Typed report: AttributeConstraintFailed { key: "engines" }.
    let report = matcher.explain_unmet_constraints(&request).await.expect("typed report builds");
    let exec_report = report
        .executors
        .iter()
        .find(|e| e.executor_id == "executor-firefox-only")
        .expect("executor present");
    assert_eq!(exec_report.unmet.len(), 1);
    match &exec_report.unmet[0].kind {
        UnmetConstraintKind::AttributeConstraintFailed { key } => {
            assert_eq!(key, "engines");
        }
        other => panic!("unexpected typed kind: {:?}", other),
    }
}

/// Verification entry `explain_unmet_constraints_structured_report`:
///
/// [`ExecutorPlacementMatcher::explain_unmet_constraints`] returns a
/// typed [`ExplainUnmetReport`] listing every executor and which
/// constraints each failed.  Suitable for direct rendering in the
/// operator UI without further parsing.  This test populates THREE
/// executors covering distinct failure modes:
///
/// * `executor-no-browser`: missing the feature entirely (NotAdvertised)
/// * `executor-old-browser`: advertises a too-old version
///   (VersionMismatch with advertised + required strings)
/// * `executor-firefox-only`: advertises `engines = ["firefox"]` but
///   the requirement asks for Contains("chromium")
///   (AttributeConstraintFailed { key: "engines" })
///
/// The report enumerates each executor with its typed unmet list;
/// the placement would fail (no viable executor) and the report
/// signals so via `placement_would_fail()`.
#[tokio::test]
async fn explain_unmet_constraints_structured_report() {
    let (db, _dir) = fresh_db().await;
    let store = ExecutorFeaturesStore::new(db.pool());

    store
        .replace_features(
            "executor-firefox-only",
            &[descriptor(
                "browser.automation",
                "1.5.0",
                vec![("engines", json!(["firefox"]))],
                FeatureScope::SystemWide,
                FeatureHealth::Available,
            )],
        )
        .await
        .expect("replace features for firefox-only");
    store
        .replace_features(
            "executor-no-browser",
            &[descriptor(
                "os.linux",
                "1.0.0",
                vec![],
                FeatureScope::SystemWide,
                FeatureHealth::Available,
            )],
        )
        .await
        .expect("replace features for no-browser");
    store
        .replace_features(
            "executor-old-browser",
            &[descriptor(
                "browser.automation",
                "0.9.0",
                vec![("engines", json!(["chromium"]))],
                FeatureScope::SystemWide,
                FeatureHealth::Available,
            )],
        )
        .await
        .expect("replace features for old-browser");

    let matcher = ExecutorPlacementMatcher::new(db.pool());
    let mut req = required("browser.automation", ">=1.0");
    req.attribute_constraints.push(AttributeConstraint::Contains {
        key: "engines".to_string(),
        value: json!("chromium"),
    });
    let request = SessionPlacementRequest::new(vec![req]);

    let report = matcher.explain_unmet_constraints(&request).await.expect("typed report builds");

    // Report is in stable order by executor_id ascending.
    let ids: Vec<&str> = report.executors.iter().map(|e| e.executor_id.as_str()).collect();
    assert_eq!(
        ids,
        vec![
            "executor-firefox-only",
            "executor-no-browser",
            "executor-old-browser"
        ],
        "executors enumerated in stable lex order"
    );

    // executor-firefox-only: AttributeConstraintFailed { key: "engines" }
    let firefox = &report.executors[0];
    assert_eq!(firefox.unmet.len(), 1);
    assert_eq!(firefox.unmet[0].feature_name.as_str(), "browser.automation");
    match &firefox.unmet[0].kind {
        UnmetConstraintKind::AttributeConstraintFailed { key } => {
            assert_eq!(key, "engines");
        }
        other => panic!(
            "firefox-only: expected AttributeConstraintFailed, got {:?}",
            other
        ),
    }

    // executor-no-browser: NotAdvertised
    let no_browser = &report.executors[1];
    assert_eq!(no_browser.unmet.len(), 1);
    assert_eq!(
        no_browser.unmet[0].feature_name.as_str(),
        "browser.automation"
    );
    assert!(matches!(
        no_browser.unmet[0].kind,
        UnmetConstraintKind::NotAdvertised
    ));

    // executor-old-browser: VersionMismatch with the advertised version
    let old = &report.executors[2];
    assert_eq!(old.unmet.len(), 1);
    match &old.unmet[0].kind {
        UnmetConstraintKind::VersionMismatch {
            advertised,
            required,
        } => {
            assert_eq!(advertised, "0.9.0");
            assert!(
                required.contains(">=1") || required.contains(">= 1"),
                "expected required range to mention >=1, got {:?}",
                required
            );
        }
        other => panic!("old-browser: expected VersionMismatch, got {:?}", other),
    }

    // No executor is viable.
    assert!(report.viable_executor_ids().is_empty());
    assert!(report.placement_would_fail());

    // The typed report is serializable to JSON so the WebUI / CLI can
    // consume it directly.  Round-trip: serialize and re-deserialize.
    let json_str = serde_json::to_string(&report).expect("serialize report");
    let decoded: ah_local_db::placement::ExplainUnmetReport =
        serde_json::from_str(&json_str).expect("decode report");
    assert_eq!(decoded, report, "JSON round-trip is identity");
}
