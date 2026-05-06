// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Regression coverage for the fs-snapshots harness provider feature wiring.
//!
//! The `ah-fs-snapshots` package pulls in `fs-snapshots-test-harness` as a
//! dev-dependency with provider features enabled. Those harness features must
//! forward to the real provider crate features, otherwise the harness compiles
//! with ZFS/Btrfs scenarios enabled but cannot import the matching provider
//! types from `ah_fs_snapshots`.

#[test]
fn harness_provider_features_export_real_provider_types() {
    fs_snapshots_test_harness::assert_enabled_provider_feature_exports();
}
