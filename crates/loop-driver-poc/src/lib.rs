// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Loop Driver PoC Library
//!
//! This library exposes the core types and functionality of the loop-driver-poc
//! for use by tests and other consumers.
//!
//! Note: The `evidence` module is not exported from the library because it
//! depends on internal binary modules (coordinator, verification, etc.).
//! For testing EvidenceCollector, use the integration tests in the binary.

// Declare modules that are shared between lib and binary
pub mod snapshot_config;

// Re-export common types for convenience
pub use snapshot_config::{SnapshotConfig, SnapshotManager, SnapshotRecord};
