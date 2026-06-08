// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Per-host feature probes for executor capability advertisement.
//!
//! Each [`Probe`] impl detects one feature group at runtime (e.g. browser
//! engines, accessibility frameworks, VM backends, GPU devices). The
//! [`ProbeRunner`] executes all enabled probes in parallel with a bounded
//! per-probe timeout and returns a `Vec<FeatureDescriptor>` + the
//! canonical [`FeatureSetHash`] over that set.
//!
//! Probes are best-effort host detection that populate
//! `Vec<FeatureDescriptor>`. Missing features → not advertised; degraded
//! features → `FeatureHealth::Degraded` with a reason. No protocol wire
//! format yet (that is M8.d).
//!
//! [`FeatureSetHash`]: ah_domain_types::executor_features::FeatureSetHash

// Most probes are zero-sized unit structs that derive `Default`. We
// intentionally call `Foo::default()` everywhere so the construction
// site is uniform with non-unit probes like `NetworkEgressPublicProbe`
// (which has fields).
#![allow(clippy::default_constructed_unit_structs)]

pub mod manifest;
pub mod manifest_watcher;
pub mod probes;
pub mod runner;

pub use manifest::{FeatureManifest, FeatureOverride, MergedFeatures, merge_with_manifest};
pub use manifest_watcher::{ManifestWatcher, ProbeOutcomeWithManifest};
pub use probes::Probe;
pub use runner::{ProbeOutcome, ProbeRunner};
