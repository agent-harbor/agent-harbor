// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Filesystem snapshot domain types.
//!
//! This module contains types related to filesystem snapshots and workspace isolation
//! that are shared across different components of the Agent Harbor system.

use serde::{Deserialize, Serialize};

/// Provider kinds for filesystem snapshot operations.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "clap", derive(clap::ValueEnum))]
#[serde(rename_all = "lowercase")]
pub enum SnapshotProviderKind {
    /// Auto-detect the best provider for the given path.
    Auto,
    /// ZFS snapshot provider.
    Zfs,
    /// Btrfs snapshot provider.
    Btrfs,
    /// AgentFS user-space filesystem provider.
    AgentFs,
    /// Git-based snapshot provider.
    Git,
    /// Disable snapshotting entirely.
    Disable,
}

/// Working copy modes for prepared workspaces.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "clap", derive(clap::ValueEnum))]
#[serde(rename_all = "kebab-case")]
pub enum WorkingCopyMode {
    /// Auto-detect the best working copy mode.
    Auto,
    /// Use copy-on-write overlay mounting to preserve path stability.
    CowOverlay,
    /// Use a separate worktree directory.
    Worktree,
    /// Execute directly in the original working copy (no isolation).
    InPlace,
}
