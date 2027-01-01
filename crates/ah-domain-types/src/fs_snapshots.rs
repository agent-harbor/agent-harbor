// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Filesystem snapshot domain types.
//!
//! This module contains types related to filesystem snapshots and workspace isolation
//! that are shared across different components of the Agent Harbor system.

use serde::{Deserialize, Serialize};

/// The name prefixes of the subvolumes the Btrfs provider makes beside a
/// workspace; a unique id follows. A sandbox hides them by these names.
pub const BTRFS_WORKSPACE_PREFIX: &str = "ah_workspace_";
/// See [`BTRFS_WORKSPACE_PREFIX`]: a branch made from a snapshot.
pub const BTRFS_BRANCH_PREFIX: &str = "ah_branch_";
/// See [`BTRFS_WORKSPACE_PREFIX`]: a read-only snapshot of a session.
pub const BTRFS_SESSION_SNAPSHOT_PREFIX: &str = "ah_session_snapshot_";

/// Whether `name` is one the Btrfs provider gives the subvolumes it makes.
pub fn is_btrfs_provider_copy(name: &str) -> bool {
    [
        BTRFS_WORKSPACE_PREFIX,
        BTRFS_BRANCH_PREFIX,
        BTRFS_SESSION_SNAPSHOT_PREFIX,
    ]
    .iter()
    .any(|prefix| name.strip_prefix(prefix).is_some_and(|id| !id.is_empty()))
}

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
    /// AgentHarborFS user-space filesystem provider.
    AgentHarborFs,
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
    /// Guarantee source repo isolation: try CoW overlay, fall back to worktree.
    /// Never falls back to in-place.
    ///
    /// Accepts the CLI value `auto` (the spec-mandated name per
    /// `specs/FS-Snapshots/FS-Snapshots-Overview.md` §"Configuration")
    /// in addition to `isolated`. Both decode to this variant; the
    /// canonical serialized name remains `isolated` for backward
    /// compatibility with existing TOML/JSON configs.
    #[cfg_attr(feature = "clap", value(alias = "auto"))]
    Isolated,
    /// Use copy-on-write overlay mounting to preserve path stability.
    CowOverlay,
    /// Use a separate worktree directory.
    Worktree,
    /// Execute directly in the original working copy (no isolation).
    InPlace,
}

impl WorkingCopyMode {
    /// Convert to the kebab-case string representation used by clap and CLI arguments.
    pub fn as_str(&self) -> &'static str {
        match self {
            WorkingCopyMode::Isolated => "isolated",
            WorkingCopyMode::CowOverlay => "cow-overlay",
            WorkingCopyMode::Worktree => "worktree",
            WorkingCopyMode::InPlace => "in-place",
        }
    }
}

/// JSON output structure from the `ah agent workspace prepare --json` command.
///
/// This type is used for serializing the result of workspace preparation
/// and for deserializing the output when invoking the workspace prepare command
/// as a subprocess.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspacePrepareOutput {
    /// The path to the prepared workspace where the agent should execute.
    pub exec_path: std::path::PathBuf,
    /// The working copy mode that was used (e.g., "worktree", "cow-overlay", "in-place").
    pub working_copy: String,
    /// The snapshot provider that was used (e.g., "git", "zfs", "btrfs", "none").
    pub provider: String,
    /// An optional cleanup token that can be used to clean up the workspace later.
    pub cleanup_token: Option<String>,
    /// The git branch created for this task (if --task-id was provided).
    ///
    /// When a task ID is provided during workspace preparation, a git branch with
    /// that name is created and checked out in the prepared workspace. This ensures
    /// the agent works on an isolated branch from the start, enabling easier PR
    /// creation and task tracking.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_branch: Option<String>,

    /// The provider-agnostic branch/ownership-root id minted by `ah branch
    /// create` (M17). This is a **superset** field over the former `ah agent
    /// workspace prepare --json` contract: it is emitted by `ah branch create`
    /// but omitted (via `skip_serializing_if`) by any legacy caller that leaves
    /// it `None`, keeping the remaining fields byte-compatible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch_id: Option<String>,

    /// How a process enters an AgentHarborFS **interpose** branch: the
    /// daemon endpoint the interpose shim connects to and the daemon's own
    /// branch id it binds to (`specs/CLI/snapshot.md` § `ah branch exec`,
    /// "Branches isolated by process interposition"). `ah branch create`
    /// records it with the working copy; `None` (and omitted) for every
    /// other provider, whose working copy is a directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interpose: Option<InterposeBindingOutput>,

    /// Why each skipped hook was skipped, for the launcher to show: a sandboxed
    /// session's branch is made without a repository's or workspace's branch
    /// hook (`specs/Configuration.md` § "[branch] Section"). Omitted when no
    /// hook was skipped.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped_hooks: Vec<String>,
}

/// The interpose binding of a prepared AgentHarborFS interpose branch
/// ([`WorkspacePrepareOutput::interpose`]).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct InterposeBindingOutput {
    /// The AgentHarborFS daemon endpoint serving the branch.
    pub endpoint: std::path::PathBuf,
    /// The daemon's id of the branch.
    pub branch_id: String,
}
