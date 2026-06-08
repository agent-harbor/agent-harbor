// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration test: merge the default probe library output with a
//! tempfile manifest containing one extra feature and one override.
//!
//! Verifies that `ManifestWatcher::refresh` produces a feature list
//! that contains both the probe results and the manifest-added feature,
//! and that the override is applied to the matching probe-discovered
//! entry's health field.

#![allow(clippy::disallowed_methods)] // integration test prints discovered features for human inspection

use ah_domain_types::executor_features::FeatureHealth;
use ah_executor_features::{ManifestWatcher, ProbeRunner};
use std::sync::Arc;
use std::time::Duration;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn manifest_merge_with_default_probes() {
    let dir = tempfile::TempDir::new().expect("create temp dir");
    let path = dir.path().join("executor-features.yaml");

    // Manifest: add one non-canonical feature + force-disable the
    // host-OS feature via an override (we use `os.<host>` because the
    // OS probe is the one probe guaranteed to fire on every CI host).
    let host_os = match std::env::consts::OS {
        "linux" => "os.linux",
        "macos" => "os.macos",
        "windows" => "os.windows",
        other => panic!("unsupported host OS {other:?}"),
    };
    let yaml = format!(
        r#"
features:
  - name: example.internal_doc_signer
    version: "1.0"
    attributes:
      ca: "internal-pki-root"
    scope: system_wide
    health: available

overrides:
  - name: {host_os}
    health:
      unavailable:
        reason: "manifest override for integration test"
"#
    );
    tokio::fs::write(&path, yaml).await.expect("write manifest");

    // Build a runner with the default probe library and merge.
    let mut runner = ProbeRunner::with_default_timeout(Duration::from_secs(10));
    runner.register_default_probes();
    let watcher = Arc::new(ManifestWatcher::new(path.clone(), Arc::new(runner)));
    let snapshot = watcher.refresh().await.expect("refresh");

    // Human-friendly output for the integration log.
    eprintln!(
        "Merged {} features, {} unmatched overrides:",
        snapshot.features.len(),
        snapshot.unmatched_overrides.len(),
    );
    for feature in &snapshot.features {
        eprintln!(
            "  - {} v{} scope={:?} health={:?} attrs={}",
            feature.name.as_str(),
            feature.version,
            feature.scope,
            feature.health,
            serde_json::to_string(&feature.attributes).unwrap_or_default(),
        );
    }
    if !snapshot.unmatched_overrides.is_empty() {
        eprintln!(
            "  Unmatched overrides: {:?}",
            snapshot.unmatched_overrides.iter().map(|n| n.as_str()).collect::<Vec<_>>(),
        );
    }
    if !snapshot.probe_outcome.skipped.is_empty() {
        eprintln!("  Skipped probes: {:?}", snapshot.probe_outcome.skipped);
    }

    // The manifest-added non-canonical feature is present.
    let has_extra = snapshot
        .features
        .iter()
        .any(|f| f.name.as_str() == "example.internal_doc_signer");
    assert!(
        has_extra,
        "manifest-added feature `example.internal_doc_signer` should appear in the merged set"
    );

    // The probe-discovered host-OS feature is present and overridden.
    let host = snapshot
        .features
        .iter()
        .find(|f| f.name.as_str() == host_os)
        .unwrap_or_else(|| panic!("host OS feature `{host_os}` should be present"));
    match &host.health {
        FeatureHealth::Unavailable { reason } => {
            assert_eq!(reason, "manifest override for integration test");
        }
        other => {
            panic!("expected manifest override to flip {host_os} to Unavailable; got {other:?}")
        }
    }

    // No unmatched overrides — the override targeted a real probe
    // result.
    assert!(
        snapshot.unmatched_overrides.is_empty(),
        "unmatched overrides should be empty: got {:?}",
        snapshot.unmatched_overrides
    );

    // The hash is non-zero (we should always have at least one feature).
    assert!(
        !snapshot.features.is_empty(),
        "default probes should yield at least the host-OS feature plus the manifest-added one"
    );
}
