// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the Phase E.2 install-time placement
//! service.  Each test:
//!
//! 1. Opens a fresh on-disk SQLite database in a tempdir (per-test
//!    file pattern, no `:memory:`).
//! 2. Populates the `executor_features` table via
//!    [`ExecutorFeaturesStore`].
//! 3. Registers a fake adapter manifest into the [`ManifestStore`].
//! 4. Wires a tiny [`InstallChannelLookup`] mock and asks
//!    [`InstallPlacementService::evaluate`] for the answer.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use ah_ampa_manifest::AdapterManifest;
use ah_ampa_placement::{
    InstallChannelLookup, InstallPlacementError, InstallPlacementService, ManifestStore,
};
use ah_domain_types::executor_features::{
    AttributeConstraint, FeatureDescriptor, FeatureHealth, FeatureName, FeatureScope,
    RequiredFeature,
};
use ah_local_db::{Database, ExecutorFeaturesStore, PoolConfig};
use semver::VersionReq;
use serde_json::json;
use tempfile::TempDir;

async fn fresh_db() -> (Database, TempDir) {
    let dir = tempfile::tempdir().expect("create tempdir");
    let path = dir.path().join("ampa_placement.sqlite");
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

/// Simple in-memory mock that maps install_id -> channel_type.
#[derive(Default, Clone)]
struct MockInstallLookup {
    by_id: Arc<std::sync::Mutex<HashMap<i64, String>>>,
}

impl MockInstallLookup {
    fn insert(&self, id: i64, channel_type: &str) {
        self.by_id.lock().unwrap().insert(id, channel_type.to_string());
    }
}

#[async_trait::async_trait]
impl InstallChannelLookup for MockInstallLookup {
    async fn lookup_channel_type(
        &self,
        install_id: i64,
    ) -> Result<Option<String>, InstallPlacementError> {
        Ok(self.by_id.lock().unwrap().get(&install_id).cloned())
    }
}

/// Build a UI-automation manifest for the given channel with the
/// caller-supplied `required_executor_features` list.  Used across
/// multiple tests.  Mirrors the canonical
/// `tests/fixtures/mastodon_ui_v1_1.json` wire shape.
fn make_ui_manifest(channel_type: &str, requires: Vec<RequiredFeature>) -> AdapterManifest {
    let required_json: Vec<serde_json::Value> = requires
        .into_iter()
        .map(|r| serde_json::to_value(r).expect("serialize required feature"))
        .collect();
    let manifest_json = serde_json::json!({
        "schema_version": "ampa-manifest/v1.1",
        "name": format!("fake-{}", channel_type),
        "channel_type": channel_type,
        "version": "1.0.0",
        "protocol_versions": [1, 1.1],
        "binary": "/usr/bin/fake-ui",
        "args": ["serve", "--stdio"],
        "transport": { "kind": "stdio_json_rpc", "framing": "newline_delimited" },
        "capabilities": {
            "conversation_unit": "sliding_window",
            "body_format": "plain_text",
            "mention_resolution": { "kind": "addressed" },
            "auth_model": { "kind": "credentials" },
            "webhook_signature_scheme": { "kind": "none" },
            "recommended_inbound_transport": "gateway_ws",
            "attention_capability": { "kind": "full_read_act_on_mention" },
            "supports_threading": "flat_replies",
            "supports_attachments": false,
            "adapter_class": "ui_automation",
            "required_executor_features": required_json,
            "requires_browser_profile": true,
            "requires_desktop_session": false,
            "requires_human_bootstrap": true,
            "may_request_human_attention": true,
            "session_persistence": "cookies_in_profile",
            "expected_volume": "low_marketing",
            "terms_of_service_url": "https://example.org/tos"
        },
        "install_form_schema": { "fields": [] },
        "custom_tools": [],
        "common_tools_opt_in": [],
        "security": {
            "sandbox": "vm_required",
            "filesystem_access": "configured_paths",
            "network_access": "outbound_only"
        },
        "process_lifecycle": {
            "per_install_session": true,
            "max_concurrent_sessions": 1,
            "respawn_policy": "on_crash"
        },
        "minimum_host_version": "0.1.0"
    });
    let (manifest, _warnings) =
        AdapterManifest::parse_json_str(&manifest_json.to_string()).expect("parse manifest");
    manifest
}

fn required(name: &str, req: &str) -> RequiredFeature {
    RequiredFeature {
        name: FeatureName::new(name).expect("name"),
        version_req: VersionReq::parse(req).expect("req"),
        attribute_constraints: vec![],
        scope_required: None,
    }
}

/// E.2 deliverable: the service resolves required features from the
/// registered manifest.  Register a fake `test-ui` manifest with two
/// required features; install id 7 belongs to that channel; the
/// service returns those features verbatim.
#[tokio::test]
async fn placement_service_resolves_required_features_from_manifest() {
    let (db, _dir) = fresh_db().await;

    let store = ManifestStore::new();
    let feat_a = required("browser.automation", ">=1.0");
    let feat_b = required("os.linux", ">=1.0");
    let manifest = make_ui_manifest("test-ui", vec![feat_a.clone(), feat_b.clone()]);
    store.register(manifest);

    let lookup = MockInstallLookup::default();
    lookup.insert(7, "test-ui");

    let service = InstallPlacementService::new(store, Arc::new(lookup), db.pool());

    let resolved = service.resolve_required_features(7).await.expect("resolve ok");
    assert_eq!(resolved.channel_type, "test-ui");
    assert!(resolved.manifest_registered);
    assert_eq!(resolved.required_features.len(), 2);
    assert_eq!(
        resolved.required_features[0].name.as_str(),
        "browser.automation"
    );
    assert_eq!(resolved.required_features[1].name.as_str(), "os.linux");
}

/// E.2 deliverable: with two executors, only the one that advertises
/// the required features is a candidate.  This proves the placement
/// service routes the resolved features into the matcher.
#[tokio::test]
async fn placement_service_picks_matching_executor() {
    let (db, _dir) = fresh_db().await;
    let efs = ExecutorFeaturesStore::new(db.pool());

    // Executor A has browser.automation; B has only vm.kvm.
    efs.replace_features(
        "executor-a",
        &[descriptor(
            "browser.automation",
            "1.5.0",
            vec![],
            FeatureScope::SystemWide,
            FeatureHealth::Available,
        )],
    )
    .await
    .expect("replace A");
    efs.replace_features(
        "executor-b",
        &[descriptor(
            "vm.kvm",
            "1.0.0",
            vec![],
            FeatureScope::SystemWide,
            FeatureHealth::Available,
        )],
    )
    .await
    .expect("replace B");

    let store = ManifestStore::new();
    store.register(make_ui_manifest(
        "test-ui",
        vec![required("browser.automation", ">=1.0")],
    ));

    let lookup = MockInstallLookup::default();
    lookup.insert(42, "test-ui");

    let service = InstallPlacementService::new(store, Arc::new(lookup), db.pool());
    let placement = service.evaluate(42).await.expect("evaluate");

    assert_eq!(placement.install_id, 42);
    assert_eq!(placement.channel_type, "test-ui");
    assert!(placement.manifest_registered);
    assert_eq!(placement.required_features.len(), 1);
    assert_eq!(placement.candidates.len(), 1);
    assert_eq!(placement.candidates[0].executor_id, "executor-a");
    assert!(placement.is_satisfiable());
}

/// E.2 deliverable: when no executor satisfies the constraints, the
/// service returns `candidates = []` and a populated `unmet_report`.
/// The result is NOT an error — the report is the answer.
#[tokio::test]
async fn placement_service_no_matching_executor_returns_unmet() {
    let (db, _dir) = fresh_db().await;
    let efs = ExecutorFeaturesStore::new(db.pool());

    // Only A is enrolled, advertising browser.automation with the
    // wrong engine.
    efs.replace_features(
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
    .expect("replace");

    let mut req = required("browser.automation", ">=1.0");
    req.attribute_constraints.push(AttributeConstraint::Contains {
        key: "engines".to_string(),
        value: json!("chromium"),
    });

    let store = ManifestStore::new();
    store.register(make_ui_manifest("test-ui", vec![req]));

    let lookup = MockInstallLookup::default();
    lookup.insert(99, "test-ui");

    let service = InstallPlacementService::new(store, Arc::new(lookup), db.pool());
    let placement = service.evaluate(99).await.expect("evaluate");

    assert!(placement.candidates.is_empty(), "no candidate matches");
    assert!(!placement.is_satisfiable());
    assert!(
        placement.unmet_report.placement_would_fail(),
        "typed report agrees the placement is unsatisfiable"
    );
    // The single enrolled executor appears in the report with its
    // attribute-mismatch failure.
    let exec = placement
        .unmet_report
        .executors
        .iter()
        .find(|e| e.executor_id == "executor-firefox-only")
        .expect("executor present in report");
    assert_eq!(exec.unmet.len(), 1);
    assert_eq!(exec.unmet[0].feature_name.as_str(), "browser.automation");
}

/// E.2 deliverable: install_id that does not exist returns
/// `InstallNotFound`.  This is the path the REST endpoint maps to
/// 404.
#[tokio::test]
async fn placement_service_install_not_found() {
    let (db, _dir) = fresh_db().await;

    let store = ManifestStore::new();
    let lookup = MockInstallLookup::default();
    // Note: no install registered.

    let service = InstallPlacementService::new(store, Arc::new(lookup), db.pool());
    let err = service.evaluate(404).await.expect_err("install missing");
    assert!(matches!(err, InstallPlacementError::InstallNotFound));
}

/// E.2 deliverable: when the install's channel_type has no
/// registered manifest (the in-tree adapter case), the service
/// answers with an empty required-feature list + `manifest_registered
/// = false`.  Every advertising executor becomes a viable candidate
/// (identity-filter semantics).
#[tokio::test]
async fn placement_service_unregistered_channel_returns_empty_constraints() {
    let (db, _dir) = fresh_db().await;
    let efs = ExecutorFeaturesStore::new(db.pool());
    efs.replace_features(
        "executor-x",
        &[descriptor(
            "os.linux",
            "1.0.0",
            vec![],
            FeatureScope::SystemWide,
            FeatureHealth::Available,
        )],
    )
    .await
    .expect("replace");

    let store = ManifestStore::new(); // empty store
    let lookup = MockInstallLookup::default();
    lookup.insert(11, "in-tree-slack");

    let service = InstallPlacementService::new(store, Arc::new(lookup), db.pool());
    let placement = service.evaluate(11).await.expect("evaluate");

    assert_eq!(placement.channel_type, "in-tree-slack");
    assert!(!placement.manifest_registered);
    assert!(placement.required_features.is_empty());
    // Identity filter: every executor with any advertised row.
    assert_eq!(placement.candidates.len(), 1);
    assert_eq!(placement.candidates[0].executor_id, "executor-x");
    assert!(placement.is_satisfiable());
}

/// E.2 deliverable: the directory-loader scans `$AH_AMPA_MANIFEST_DIR`
/// and registers every valid manifest.  Drop one valid manifest +
/// one malformed file into a tempdir; the loader registers the valid
/// one and skips the malformed file with a warning.
#[tokio::test]
async fn manifest_store_load_directory_skips_malformed_files() {
    let dir = tempfile::tempdir().expect("tempdir");

    // Valid manifest.
    let manifest = make_ui_manifest("dir-loaded", vec![]);
    let valid_path = dir.path().join("valid.json");
    std::fs::write(&valid_path, serde_json::to_string(&manifest).expect("ser")).expect("write");

    // Malformed file.
    let bad_path = dir.path().join("bad.json");
    std::fs::write(&bad_path, "{ not json").expect("write bad");

    // A non-json file that should be ignored.
    let txt_path = dir.path().join("README.txt");
    std::fs::write(&txt_path, "ignore me").expect("write txt");

    let store = ManifestStore::new();
    let count = store.load_directory(dir.path()).expect("load");
    assert_eq!(count, 1, "exactly one valid manifest registered");
    assert!(store.get("dir-loaded").is_some());
}
