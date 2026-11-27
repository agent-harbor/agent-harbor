// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The shared operations a session subset is composed of (WA3b).
//!
//! `specs/Workspace-Repositories.md` § "Preparing a session subset", step 2:
//! the baseline is captured with `ah snapshot create`, each instance is made
//! with `ah branch create --from-snapshot`, every later step that reads or
//! writes the instance runs inside the branch through `ah branch exec`, and
//! the instance is removed with `ah branch delete` (the baseline with
//! `ah snapshot delete`). Session subsets have no provider selection,
//! provider code or launcher of their own: the store
//! ([`crate::SessionSubsetStore`]) asks for these operations through
//! [`SubsetOperations`], whose production implementation
//! (`ah_core::subset_ops::AhSubsetOperations`) runs `ah` with the command
//! lines `ah_core::branch_ops` builds. The provider is whatever the shared
//! selection picks for the baseline's root
//! ([CLI FS Snapshot Provider Selection](../../../specs/CLI-FS-Snapshot-Provider-Selection.md)).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::SessionSubsetError;
use crate::finish::FinishSubsetReport;

/// What capturing a baseline's root gave.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "kebab-case")]
pub enum Capture {
    /// A copy-on-write snapshot of the root.
    Snapshot {
        /// The snapshot id (`ah branch create --from-snapshot` takes it).
        snapshot_id: String,
        /// The provider that captured it (`zfs`, `btrfs`, `agentharborfs`).
        provider: String,
        /// The provider's own name for it (a ZFS `<dataset>@<snapshot>`),
        /// for operators.
        native: Option<String>,
    },
    /// No copy-on-write provider serves the root, or the capture failed:
    /// the baseline is recorded without an image and every instance takes
    /// the fallback with this reason (Q6), which carries the probed
    /// providers' notes.
    NoCopyOnWrite {
        /// Why, for the session to report.
        reason: String,
    },
}

/// An instance branch `ah branch create` made.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreatedBranch {
    /// The branch id.
    pub branch_id: String,
    /// Where the provider created the working copy: the host-side address
    /// bookkeeping uses (`specs/CLI/snapshot.md`, `exec_path`). Under
    /// interpose it is the baseline's own path, which shows the branch only
    /// to processes bound to it.
    pub exec_path: PathBuf,
    /// The provider that made it.
    pub provider: String,
    /// The daemon endpoint of a branch isolated by process interposition
    /// (AgentHarborFS interpose), `None` for every other branch.
    pub interpose_endpoint: Option<PathBuf>,
}

/// Where the finishing helper runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FinishTarget<'a> {
    /// Inside a branch, by its id or live `--name` (`ah branch exec`).
    Branch(&'a str),
    /// In a plain directory (the fallback path, which has no branch).
    Directory(&'a Path),
}

/// The operations a [`crate::SessionSubsetStore`] composes.
///
/// Each one is a separable `ah` operation; an implementation never selects
/// a provider of its own. Every method is idempotent where cleanup needs it:
/// deleting what is already gone succeeds.
pub trait SubsetOperations: Send + Sync {
    /// Capture `root` as a baseline (`ah snapshot create --workspace-path
    /// <root>`), named `name`. A root no copy-on-write provider serves (only
    /// Git qualifies, or none), and a failed capture, give
    /// [`Capture::NoCopyOnWrite`] with the reason.
    fn capture(&self, name: &str, root: &Path) -> Capture;

    /// Whether the provider still holds snapshot `snapshot_id`. A baseline
    /// whose snapshot is gone takes the fallback.
    fn snapshot_held(&self, snapshot_id: &str) -> Result<bool, SessionSubsetError>;

    /// Create a root branch named `name` of snapshot `snapshot_id`, whose
    /// source is `cwd` (`ah branch create --from-snapshot <snapshot>
    /// --working-copy cow-overlay --cwd <cwd> --name <name>`).
    fn create_branch(
        &self,
        name: &str,
        snapshot_id: &str,
        cwd: &Path,
    ) -> Result<CreatedBranch, SessionSubsetError>;

    /// Run the finishing helper (`ah agent workspace finish-subset --plan
    /// <plan>`) at `target`: inside the branch through `ah branch exec`, or
    /// in a plain directory. Its report names where the instance was for it
    /// and what it parked.
    fn finish(
        &self,
        target: FinishTarget<'_>,
        plan: &Path,
    ) -> Result<FinishSubsetReport, SessionSubsetError>;

    /// Delete branch `handle` (an id or live `--name`) through
    /// `ah branch delete`, which discharges its cleanup obligation and
    /// deletes that branch only. A branch that does not exist is not an
    /// error.
    fn delete_branch(&self, handle: &str) -> Result<(), SessionSubsetError>;

    /// Release snapshot `snapshot_id` through `ah snapshot delete`. A
    /// snapshot that does not exist is not an error.
    fn delete_snapshot(&self, snapshot_id: &str) -> Result<(), SessionSubsetError>;

    /// The paths through which the provider of `branch` exposes copies other
    /// than the session's own instance (snapshot directories, the rest of a
    /// clone, other branches, control endpoints), hidden from a hosted
    /// (`enforced`) session. The session's own root, `branch.exec_path`,
    /// stays reachable below any of them.
    fn hosted_private_paths(&self, baseline_root: &Path, branch: &CreatedBranch) -> Vec<PathBuf>;
}
