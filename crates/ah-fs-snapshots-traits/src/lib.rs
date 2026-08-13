// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Common traits and types for filesystem snapshot providers.
//!
//! This crate contains the shared abstractions used by all filesystem snapshot providers
//! to avoid circular dependencies between the main crate and provider implementations.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub mod error;

/// Result type for filesystem snapshot operations.
pub type Result<T> = std::result::Result<T, Error>;

/// Error type for filesystem snapshot operations.
pub use error::Error;

// Re-export domain types for convenience
pub use ah_domain_types::{SnapshotProviderKind, WorkingCopyMode};

/// Capabilities detected for a provider on a given repository path.
#[derive(Clone, Debug)]
pub struct ProviderCapabilities {
    /// The kind of provider.
    pub kind: SnapshotProviderKind,
    /// Capability score (higher is better, 0-100).
    pub score: u8,
    /// Whether this provider supports copy-on-write overlay mode.
    pub supports_cow_overlay: bool,
    /// Detection notes shown in diagnostics.
    pub notes: Vec<String>,
    /// Provider-specific metadata extracted during detection.
    ///
    /// Keys and values are provider-defined. These are surfaced as `provider_data`
    /// in CLI health output (both human-readable and JSON).
    pub metadata: HashMap<String, String>,
}

/// A prepared workspace ready for agent execution.
#[derive(Clone, Debug)]
pub struct PreparedWorkspace {
    /// Path where agent processes should run.
    pub exec_path: PathBuf,
    /// The working copy mode used.
    pub working_copy: WorkingCopyMode,
    /// The provider kind used.
    pub provider: SnapshotProviderKind,
    /// Opaque handle for idempotent teardown across crashes/process boundaries.
    pub cleanup_token: String,
}

/// Reference to a snapshot created by a provider.
#[derive(Clone, Debug)]
pub struct SnapshotRef {
    /// Provider-opaque snapshot identifier.
    pub id: String,
    /// Optional user-visible label.
    pub label: Option<String>,
    /// Provider kind that created this snapshot.
    pub provider: SnapshotProviderKind,
    /// Additional metadata.
    pub meta: HashMap<String, String>,
}

/// Which workspace files a snapshot operation must capture.
///
/// Most snapshot providers capture the complete filesystem state and therefore
/// do not need to distinguish these scopes. Git-backed snapshots do: their
/// normal policy may omit untracked files, while a clean-build starting point
/// must preserve every output produced from its pristine source checkout,
/// including files ignored by the repository.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SnapshotFileScope {
    /// Use the provider's configured file-selection policy.
    #[default]
    ProviderDefault,
    /// Capture tracked, untracked, and VCS-ignored workspace files.
    ///
    /// This scope intentionally overrides VCS ignore rules. Callers must use
    /// it only for an isolated, sanitized workspace: ignored credentials or
    /// other secrets created inside that workspace are snapshot content too.
    /// It does not authorize following links or importing content from outside
    /// [`PreparedWorkspace::exec_path`]; provider-managed VCS metadata keeps
    /// the same treatment it has under [`SnapshotFileScope::ProviderDefault`].
    All,
}

/// Per-operation controls for creating a filesystem snapshot.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SnapshotOptions {
    /// Files that must be represented in the resulting snapshot.
    pub file_scope: SnapshotFileScope,
    /// Keep provider-owned cleanup authority for a long-lived snapshot.
    ///
    /// Providers may materialize additional durable ownership state when this
    /// is set. The returned [`SnapshotRef::meta`] must then carry the opaque
    /// cleanup token needed by the owning higher layer, which must persist it
    /// and eventually reclaim the snapshot. Ordinary session snapshots should
    /// leave this disabled and use their existing provider lifecycle.
    pub retain_for_explicit_cleanup: bool,
}

impl SnapshotOptions {
    /// Request a complete snapshot of the prepared workspace.
    pub const fn all_files() -> Self {
        Self {
            file_scope: SnapshotFileScope::All,
            retain_for_explicit_cleanup: false,
        }
    }

    /// Require durable, explicit cleanup authority for the snapshot.
    pub const fn retained(mut self) -> Self {
        self.retain_for_explicit_cleanup = true;
        self
    }
}

/// Information about a snapshot.
#[derive(Clone, Debug)]
pub struct SnapshotInfo {
    /// The snapshot reference.
    pub snapshot: SnapshotRef,
    /// When the snapshot was created (Unix timestamp).
    pub created_at: u64,
    /// Optional session ID this snapshot belongs to.
    pub session_id: Option<String>,
}

/// Disk-usage figures for a snapshot.
///
/// The benchmark suite uses this to attribute snapshot cost per backend
/// (ZFS, btrfs, AgentFS) rather than reporting only the logical working-tree
/// size, which is just an upper bound.
#[derive(Clone, Debug, Default)]
pub struct SnapshotUsage {
    /// Bytes uniquely held by this snapshot — the on-disk delta vs the
    /// parent snapshot, what would actually be freed if this snapshot
    /// were destroyed. `None` when the provider can't (yet) report it.
    pub used_bytes: Option<u64>,
    /// Total content bytes visible through this snapshot. Equals or
    /// exceeds `used_bytes` (the remainder is shared with parents/siblings).
    /// `None` when not reportable.
    pub referenced_bytes: Option<u64>,
    /// Whether this snapshot actually captures file content.
    ///
    /// `false` for interpose-mode AgentFS snapshots: the upper VFS only
    /// holds metadata, and workspace-passthrough writes land on the host
    /// fs outside the daemon's view, so the snapshot doesn't carry
    /// content. Reporting any positive byte count would be misleading.
    pub captures_content: bool,
    /// Optional human-readable explanation (e.g. "metadata only").
    pub notes: Option<String>,
}

/// How trustworthy a snapshot's disk-usage figures are for the
/// reclamation UI (Session-Analytics M2).
///
/// The reclamation modal must never show a *wrong* reclaimable figure.
/// Providers that model copy-on-write sharing (ZFS, btrfs-with-quotas)
/// can attribute the exclusive bytes that would actually be freed on
/// delete; providers that only know a logical size (git, content-hashed
/// AgentFS snapshots) report nominal only; providers whose snapshots do
/// not carry content at all (AgentFS interpose) are not reportable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnapshotReportability {
    /// The provider distinguishes exclusive (reclaimable) from shared
    /// bytes. `reclaimable_bytes` is what is actually freed on delete;
    /// `nominal_bytes` is the total content visible through the snapshot.
    /// Invariant: `reclaimable_bytes <= nominal_bytes`.
    Reclaimable {
        /// Bytes uniquely held by this snapshot (freed on delete).
        reclaimable_bytes: u64,
        /// Total content bytes visible through the snapshot.
        nominal_bytes: u64,
    },
    /// Only a logical/nominal size is known; the fraction that is shared
    /// with parents (and therefore *not* reclaimable) cannot be computed.
    NominalOnly {
        /// Total logical content bytes visible through the snapshot.
        nominal_bytes: u64,
    },
    /// The provider cannot attribute per-snapshot bytes at all — e.g. an
    /// AgentFS interpose snapshot whose content lives on the host fs
    /// outside the daemon's view. Showing any byte count would mislead.
    NotReportable,
}

impl SnapshotReportability {
    /// Nominal (logical) bytes when known.
    pub fn nominal_bytes(&self) -> Option<u64> {
        match self {
            SnapshotReportability::Reclaimable { nominal_bytes, .. }
            | SnapshotReportability::NominalOnly { nominal_bytes } => Some(*nominal_bytes),
            SnapshotReportability::NotReportable => None,
        }
    }

    /// Reclaimable (exclusive) bytes, only when the provider can attribute them.
    pub fn reclaimable_bytes(&self) -> Option<u64> {
        match self {
            SnapshotReportability::Reclaimable {
                reclaimable_bytes, ..
            } => Some(*reclaimable_bytes),
            SnapshotReportability::NominalOnly { .. } | SnapshotReportability::NotReportable => {
                None
            }
        }
    }

    /// Stable machine-readable label for REST/UI consumers.
    pub fn label(&self) -> &'static str {
        match self {
            SnapshotReportability::Reclaimable { .. } => "reclaimable",
            SnapshotReportability::NominalOnly { .. } => "nominalOnly",
            SnapshotReportability::NotReportable => "notReportable",
        }
    }
}

impl SnapshotUsage {
    /// Classify this snapshot's disk-usage figures for the reclamation UI.
    ///
    /// `logical_fallback` is a best-effort nominal size (e.g. the
    /// content-hash size of a persisted AgentFS snapshot, or a `du -sb`
    /// of a git worktree) used when the provider itself does not report
    /// `referenced_bytes`.
    ///
    /// Semantics:
    /// - `captures_content == false` ⇒ [`SnapshotReportability::NotReportable`]
    ///   (interpose AgentFS holds no content), regardless of any bytes.
    /// - both `used_bytes` and `referenced_bytes` present ⇒
    ///   [`SnapshotReportability::Reclaimable`] with `reclaimable` clamped
    ///   to be `<= nominal` (CoW sharing means exclusive never exceeds total).
    /// - otherwise, if a nominal figure is known (from `referenced_bytes`
    ///   or `logical_fallback`) ⇒ [`SnapshotReportability::NominalOnly`].
    /// - otherwise ⇒ [`SnapshotReportability::NotReportable`].
    pub fn reportability(&self, logical_fallback: Option<u64>) -> SnapshotReportability {
        if !self.captures_content {
            return SnapshotReportability::NotReportable;
        }
        match (self.used_bytes, self.referenced_bytes) {
            (Some(used), Some(referenced)) => SnapshotReportability::Reclaimable {
                reclaimable_bytes: used.min(referenced),
                nominal_bytes: referenced,
            },
            _ => match self.referenced_bytes.or(logical_fallback) {
                Some(nominal) => SnapshotReportability::NominalOnly {
                    nominal_bytes: nominal,
                },
                None => SnapshotReportability::NotReportable,
            },
        }
    }
}

/// Aggregated snapshot disk footprint for a session (Session-Analytics M2).
///
/// Summed to the project and global tiers by the analytics rollup. The
/// reclaim operation recomputes this after deleting a selection so the
/// indicator can update live.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SessionSnapshotFootprint {
    /// Number of snapshots counted.
    pub snapshot_count: u64,
    /// Sum of nominal (logical) bytes across all snapshots with a known size.
    pub total_nominal_bytes: u64,
    /// Sum of reclaimable (exclusive) bytes across snapshots that can
    /// attribute them. Only meaningful when `reclaimable_reportable`.
    pub total_reclaimable_bytes: u64,
    /// `true` only when *every* counted snapshot could attribute
    /// reclaimable bytes; if any snapshot is nominal-only or not
    /// reportable, the aggregate reclaimable total is a lower bound and
    /// consumers must label it accordingly.
    pub reclaimable_reportable: bool,
}

impl SessionSnapshotFootprint {
    /// Build a footprint from a set of per-snapshot reportabilities.
    pub fn from_reportabilities<'a, I>(reports: I) -> Self
    where
        I: IntoIterator<Item = &'a SnapshotReportability>,
    {
        let mut footprint = SessionSnapshotFootprint {
            reclaimable_reportable: true,
            ..SessionSnapshotFootprint::default()
        };
        let mut any = false;
        for report in reports {
            any = true;
            footprint.snapshot_count += 1;
            if let Some(nominal) = report.nominal_bytes() {
                footprint.total_nominal_bytes =
                    footprint.total_nominal_bytes.saturating_add(nominal);
            }
            match report.reclaimable_bytes() {
                Some(reclaimable) => {
                    footprint.total_reclaimable_bytes =
                        footprint.total_reclaimable_bytes.saturating_add(reclaimable);
                }
                None => footprint.reclaimable_reportable = false,
            }
        }
        // An empty set has nothing to reclaim; keep the flag honest.
        if !any {
            footprint.reclaimable_reportable = false;
        }
        footprint
    }
}

/// Why a snapshot is pinned (non-deletable) by the reclaim guard.
///
/// The active snapshot and any branch point with live descendants must
/// survive so time-travel / branch flows are not broken
/// (`specs/Public/Session-Analytics.md` §"Deletability").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnapshotPinReason {
    /// The session's current/active (head) snapshot.
    ActiveSnapshot,
    /// A branch point with at least one live descendant session/branch.
    LiveBranchPoint,
}

impl SnapshotPinReason {
    /// Stable machine-readable label for REST/UI consumers.
    pub fn label(&self) -> &'static str {
        match self {
            SnapshotPinReason::ActiveSnapshot => "activeSnapshot",
            SnapshotPinReason::LiveBranchPoint => "liveBranchPoint",
        }
    }

    /// Human-readable reason surfaced to operators.
    pub fn message(&self) -> &'static str {
        match self {
            SnapshotPinReason::ActiveSnapshot => {
                "the session's active snapshot cannot be reclaimed"
            }
            SnapshotPinReason::LiveBranchPoint => {
                "this snapshot is a branch point with live descendants and cannot be reclaimed"
            }
        }
    }
}

/// Determine whether a snapshot may be reclaimed.
///
/// Returns `Some(reason)` when the snapshot is pinned (must not be
/// deleted) and `None` when it is safe to reclaim. `is_active` is true
/// for the session's current/head snapshot; `has_live_descendants` is
/// true when the snapshot is used as a fork point by at least one live
/// branch (`used_in_branches` in the REST timeline).
pub fn snapshot_pin_reason(
    is_active: bool,
    has_live_descendants: bool,
) -> Option<SnapshotPinReason> {
    if is_active {
        Some(SnapshotPinReason::ActiveSnapshot)
    } else if has_live_descendants {
        Some(SnapshotPinReason::LiveBranchPoint)
    } else {
        None
    }
}

/// Generate a unique identifier for resources.
/// This function provides thread-safe, globally unique identifiers across all snapshot providers.
pub fn generate_unique_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    let timestamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("ah_{}_{}_{}", std::process::id(), timestamp, counter)
}

/// Core trait for filesystem snapshot providers.
pub trait FsSnapshotProvider: Send + Sync {
    /// Return the kind of this provider.
    fn kind(&self) -> SnapshotProviderKind;

    /// Detect capabilities for the current host/repo.
    fn detect_capabilities(&self, repo: &Path) -> ProviderCapabilities;

    /// Create a session workspace (independent or in-place) for the selected working-copy mode.
    fn prepare_writable_workspace(
        &self,
        repo: &Path,
        mode: WorkingCopyMode,
    ) -> Result<PreparedWorkspace>;

    /// Prepare a writable workspace by reusing an existing branch/clone/worktree.
    ///
    /// This method allows files to persist across sandbox invocations by binding
    /// to an existing branch instead of creating a new one each time.
    ///
    /// The `branch_id` format is provider-specific:
    /// - **ZFS**: Clone name (e.g., `dataset-ah_clone_xxx`) or path
    /// - **Btrfs**: Subvolume path (e.g., `/path/to/ah_branch_xxx`)
    /// - **Git**: Worktree path or identifier
    /// - **AgentFS**: Branch ID string
    ///
    /// # Arguments
    /// * `repo` - The repository path
    /// * `mode` - The working copy mode to use
    /// * `branch_id` - The provider-specific branch/clone/worktree identifier to reuse
    ///
    /// # Returns
    /// A `PreparedWorkspace` bound to the existing branch, or an error if the
    /// branch doesn't exist or cannot be reused.
    fn prepare_writable_workspace_with_branch(
        &self,
        repo: &Path,
        mode: WorkingCopyMode,
        branch_id: &str,
    ) -> Result<PreparedWorkspace> {
        // Default implementation: providers that don't support branch reuse return an error
        let _ = (repo, mode, branch_id);
        Err(Error::provider(format!(
            "{:?} provider does not support branch reuse",
            self.kind()
        )))
    }

    /// Snapshot current workspace state; label is optional UI hint.
    fn snapshot_now(&self, ws: &PreparedWorkspace, label: Option<&str>) -> Result<SnapshotRef>;

    /// Snapshot current workspace state with per-operation file selection.
    ///
    /// Providers that always capture the complete filesystem can use this
    /// default implementation. Providers with selective snapshots should
    /// override it and honor [`SnapshotOptions::file_scope`].
    fn snapshot_now_with_options(
        &self,
        ws: &PreparedWorkspace,
        label: Option<&str>,
        options: SnapshotOptions,
    ) -> Result<SnapshotRef> {
        let _ = options;
        self.snapshot_now(ws, label)
    }

    /// Read-only inspection mount for a snapshot (optional).
    fn mount_readonly(&self, snap: &SnapshotRef) -> Result<PathBuf>;

    /// Release a read-only inspection mount after the caller finishes reading.
    ///
    /// Providers that return an already-persistent snapshot path may keep the
    /// default no-op. Providers that materialize a temporary mount or worktree
    /// must override this method and reclaim the exact path. Implementations
    /// must be idempotent so cleanup remains safe after partial failures.
    fn release_readonly_mount(&self, snap: &SnapshotRef, mount_path: &Path) -> Result<()> {
        let _ = (snap, mount_path);
        Ok(())
    }

    /// Create a new writable workspace (branch) from a snapshot.
    fn branch_from_snapshot(
        &self,
        snap: &SnapshotRef,
        mode: WorkingCopyMode,
    ) -> Result<PreparedWorkspace>;

    /// List all snapshots for a directory.
    fn list_snapshots(&self, directory: &Path) -> Result<Vec<SnapshotInfo>>;

    /// Report disk-usage figures for a snapshot.
    ///
    /// Returns `Some` per-byte counts for providers that can introspect
    /// the underlying storage (ZFS via `zfs list -o used,referenced`,
    /// btrfs via `qgroup show -e`, AgentFS via the daemon's content
    /// store). The default implementation returns `None` for both byte
    /// counts and a note explaining that this provider doesn't yet
    /// expose per-snapshot usage; callers should treat the working-tree
    /// size (`du -sb`) as the logical upper bound in that case.
    ///
    /// `captures_content` defaults to `true` — providers whose snapshots
    /// are metadata-only (notably the interpose AgentFS path with a
    /// HostFs backstore) must override and set this to `false` so the
    /// bench harness doesn't attribute disk savings to a snapshot that
    /// isn't actually holding the bytes.
    fn snapshot_usage(&self, snap: &SnapshotRef) -> Result<SnapshotUsage> {
        let _ = snap;
        Ok(SnapshotUsage {
            used_bytes: None,
            referenced_bytes: None,
            captures_content: true,
            notes: Some(format!(
                "{:?} provider does not yet report per-snapshot disk usage; \
                 logical working-tree size is the upper bound",
                self.kind()
            )),
        })
    }

    /// Reclaim (destroy) a single snapshot, freeing its exclusive bytes.
    ///
    /// This is the trait-level delete verb that generalizes reclamation
    /// beyond AgentFS (Session-Analytics M2). ZFS routes through
    /// `zfs destroy` and btrfs through `btrfs subvolume delete` (both via
    /// the privileged daemon); AgentFS destroys the persisted snapshot.
    ///
    /// Callers are responsible for enforcing the pinning guard (see
    /// [`snapshot_pin_reason`]) *before* calling this — the provider only
    /// performs the physical delete.
    ///
    /// The default implementation returns an error for providers that do
    /// not support individual snapshot deletion (e.g. the git provider,
    /// whose "snapshots" are commits and free nothing when dropped).
    fn delete_snapshot(&self, snap: &SnapshotRef) -> Result<()> {
        let _ = snap;
        Err(Error::provider(format!(
            "{:?} provider does not support individual snapshot deletion",
            self.kind()
        )))
    }

    /// Cleanup/destroy any resources created by this provider (workspaces, mounts).
    fn cleanup(&self, token: &str) -> Result<()>;

    /// Transfer cleanup ownership of a prepared workspace to the caller.
    ///
    /// Providers that automatically reclaim live workspaces when dropped must
    /// override this hook and disarm that in-process safety net. The returned
    /// cleanup token remains responsible for explicit, potentially
    /// cross-process teardown. Providers without drop-based cleanup need no
    /// special handling.
    fn release_cleanup_ownership(&self, token: &str) -> Result<()> {
        let _ = token;
        Ok(())
    }
}
