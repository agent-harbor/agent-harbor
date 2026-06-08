// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration test: register every default probe and run them all.
//!
//! Constructs a [`ProbeRunner`], registers the default probes via
//! [`ProbeRunner::register_default_probes`], calls `run_all().await`,
//! and asserts the host-OS probe always returns at least one feature
//! plus the canonical hash invariant.

#![allow(clippy::disallowed_methods)] // integration test prints discovered features for human inspection

use ah_domain_types::executor_features::feature_set_hash;
use ah_executor_features::ProbeRunner;
use std::time::{Duration, Instant};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn default_probes_complete_and_produce_consistent_hash() {
    let mut runner = ProbeRunner::with_default_timeout(Duration::from_secs(10));
    runner.register_default_probes();
    let registered = runner.len();

    let started = Instant::now();
    let outcome = runner.run_all().await;
    let elapsed = started.elapsed();

    eprintln!(
        "Detected {} features in {:?} ({} registered, {} skipped, {} timed out, {} errored):",
        outcome.features.len(),
        elapsed,
        registered,
        outcome.skipped.len(),
        outcome.timed_out.len(),
        outcome.errored.len(),
    );
    for feature in &outcome.features {
        eprintln!(
            "  - {} v{} scope={:?} health={:?} attrs={}",
            feature.name.as_str(),
            feature.version,
            feature.scope,
            feature.health,
            serde_json::to_string(&feature.attributes).unwrap_or_default()
        );
    }
    if !outcome.timed_out.is_empty() {
        eprintln!("  Timed-out probes: {:?}", outcome.timed_out);
    }
    if !outcome.errored.is_empty() {
        eprintln!("  Errored probes:");
        for (id, msg) in &outcome.errored {
            eprintln!("    - {id}: {msg}");
        }
    }

    // Runner must complete in < 30s (covers all default probes).
    assert!(
        elapsed < Duration::from_secs(30),
        "default probes should finish well under 30s; took {elapsed:?}"
    );

    // The OS probe is universally applicable — at least one feature
    // must be present on any supported host OS.
    let host_os_canonical = match std::env::consts::OS {
        "linux" => Some("os.linux"),
        "macos" => Some("os.macos"),
        "windows" => Some("os.windows"),
        _ => None,
    };
    if let Some(expected) = host_os_canonical {
        let has_os = outcome.features.iter().any(|f| f.name.as_str() == expected);
        assert!(
            has_os,
            "OS probe must report {expected} on this host; got features: {:?}",
            outcome.features.iter().map(|f| f.name.as_str()).collect::<Vec<_>>()
        );
    }

    // Hash invariant.
    let expected_hash = feature_set_hash(&outcome.features);
    assert_eq!(
        outcome.hash, expected_hash,
        "outcome.hash must equal feature_set_hash(&outcome.features)"
    );

    // Platform gating: probes that don't apply on this OS must appear
    // in `outcome.skipped` rather than `outcome.timed_out` or
    // `outcome.errored`.
    if !cfg!(target_os = "linux") {
        assert!(
            outcome.skipped.iter().any(|id| id == "vm-kvm"),
            "vm-kvm must be skipped on non-Linux hosts; outcome: skipped={:?}",
            outcome.skipped
        );
    }
    if !cfg!(target_os = "macos") {
        assert!(
            outcome.skipped.iter().any(|id| id == "vm-apple-virtualization"),
            "vm-apple-virtualization must be skipped on non-macOS hosts; outcome: skipped={:?}",
            outcome.skipped
        );
        assert!(
            outcome.skipped.iter().any(|id| id == "messaging-imessage"),
            "messaging-imessage must be skipped on non-macOS hosts"
        );
        assert!(
            outcome.skipped.iter().any(|id| id == "gpu-metal"),
            "gpu-metal must be skipped on non-macOS hosts"
        );
    }
    if !cfg!(target_os = "windows") {
        assert!(
            outcome.skipped.iter().any(|id| id == "vm-hyperv"),
            "vm-hyperv must be skipped on non-Windows hosts"
        );
        assert!(
            outcome.skipped.iter().any(|id| id == "vm-wsl2"),
            "vm-wsl2 must be skipped on non-Windows hosts"
        );
    }
}
