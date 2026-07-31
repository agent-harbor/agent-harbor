// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Host-filesystem-backed `StartingPointProvider` implementation.
//!
//! [`HostFsStartingPointProvider`] is the primary production implementation
//! of the [`StartingPointProvider`] trait. It wraps a Layer 1
//! [`FsSnapshotProvider`] (ZFS, Btrfs, AgentFS, or Git) and adds
//! repository + commit + build lifecycle semantics on top.
//!
//! # Milestone scope
//!
//! - **M4** (done): Struct definition, in-memory metadata store, type mapping
//!   functions, and partial trait implementation (metadata-level CRUD).
//! - **M5** (done): Full VCS cleanup for `create_clean_clone`, build execution
//!   for `create_clean_build`, real snapshot integration, and `snapshot_meta`
//!   round-tripping for provider-specific metadata.
//! - **M7**: Replace in-memory state with SQLite for cross-restart
//!   durability.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use std::path::Path;

use ah_domain_types::fs_snapshots::{SnapshotProviderKind, WorkingCopyMode};
use ah_domain_types::starting_point::{
    BuildConfig, StartingPoint, StartingPointArtifact, StartingPointId, StartingPointKind,
    StorageBackend, StorageStats,
};
use ah_fs_snapshots_traits::{FsSnapshotProvider, PreparedWorkspace, SnapshotOptions, SnapshotRef};
use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use wait_timeout::ChildExt;

use crate::provider::StartingPointProvider;

const DEFAULT_GIT_COMMAND_TIMEOUT: Duration = Duration::from_secs(30);

fn git_command_timeout() -> Duration {
    std::env::var("AH_STARTING_POINT_GIT_TIMEOUT_SECS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|seconds| *seconds > 0)
        .map(Duration::from_secs)
        .unwrap_or(DEFAULT_GIT_COMMAND_TIMEOUT)
}

fn run_git_command(
    cwd: &std::path::Path,
    args: &[&str],
    operation: &str,
) -> Result<std::process::Output> {
    let timeout = git_command_timeout();
    let mut child = std::process::Command::new("git")
        .args(args)
        .current_dir(cwd)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .with_context(|| {
            format!(
                "failed to start git {operation} in workspace {}",
                cwd.display()
            )
        })?;

    match child
        .wait_timeout(timeout)
        .with_context(|| format!("failed to wait for git {operation}"))?
    {
        Some(_) => child
            .wait_with_output()
            .with_context(|| format!("failed to collect git {operation} output")),
        None => {
            let _ = child.kill();
            let output = child
                .wait_with_output()
                .with_context(|| format!("failed to collect timed-out git {operation} output"))?;
            bail!(
                "git {operation} timed out after {:?} in {}; stdout: {}; stderr: {}",
                timeout,
                cwd.display(),
                String::from_utf8_lossy(&output.stdout).trim(),
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
    }
}

fn ensure_git_success(output: std::process::Output, operation: &str) -> Result<String> {
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    if output.status.success() {
        Ok(stdout)
    } else {
        bail!(
            "git {operation} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )
    }
}

fn resolve_workspace_commit(cwd: &std::path::Path, commit: &str) -> Result<String> {
    let commit_object = format!("{commit}^{{commit}}");
    let output = run_git_command(
        cwd,
        &["rev-parse", "--verify", "--end-of-options", &commit_object],
        "rev-parse commit",
    )?;
    let resolved = ensure_git_success(output, "rev-parse commit")?;
    let resolved = resolved.trim();
    if resolved.is_empty() || !resolved.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        bail!("git rev-parse commit returned an invalid object id: {resolved:?}");
    }
    Ok(resolved.to_owned())
}

fn workspace_head_matches_commit(cwd: &std::path::Path, resolved_commit: &str) -> Result<bool> {
    let output = run_git_command(cwd, &["rev-parse", "HEAD"], "rev-parse HEAD")?;
    let head = ensure_git_success(output, "rev-parse HEAD")?;
    Ok(head.trim() == resolved_commit)
}

fn checkout_workspace_commit(cwd: &std::path::Path, commit: &str) -> Result<()> {
    let resolved_commit = resolve_workspace_commit(cwd, commit)?;
    if workspace_head_matches_commit(cwd, &resolved_commit)? {
        return Ok(());
    }

    let output = run_git_command(
        cwd,
        &["checkout", "--detach", "--force", &resolved_commit],
        "checkout",
    )?;
    ensure_git_success(output, "checkout").map(|_| ())
}

fn clean_workspace(cwd: &std::path::Path) -> Result<()> {
    let output = run_git_command(cwd, &["clean", "-fdx"], "clean")?;
    ensure_git_success(output, "clean").map(|_| ())
}

fn commit_distance_if_ancestor(
    repo: &Path,
    ancestor: &str,
    descendant: &str,
) -> Result<Option<u64>> {
    let output = run_git_command(
        repo,
        &["merge-base", "--is-ancestor", ancestor, descendant],
        "merge-base --is-ancestor",
    )?;

    if output.status.success() {
        let range = format!("{ancestor}..{descendant}");
        let count_output =
            run_git_command(repo, &["rev-list", "--count", &range], "rev-list --count")?;
        let count = ensure_git_success(count_output, "rev-list --count")?;
        let distance = count.trim().parse::<u64>().with_context(|| {
            format!(
                "git rev-list --count returned a non-integer distance for range {range:?}: {count:?}"
            )
        })?;
        return Ok(Some(distance));
    }

    if output.status.code() == Some(1) {
        return Ok(None);
    }

    bail!(
        "git merge-base --is-ancestor failed: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    )
}

// ---------------------------------------------------------------------------
// Internal state
// ---------------------------------------------------------------------------

/// In-memory metadata store for starting points.
///
/// Protected by `Arc<Mutex<...>>` to satisfy `Send + Sync` requirements.
/// Will be replaced by SQLite persistence in M7 for cross-restart durability.
struct HostFsState {
    /// All known starting points, ordered by insertion time.
    starting_points: Vec<StartingPoint>,
}

impl HostFsState {
    /// Create a new empty state.
    fn new() -> Self {
        Self {
            starting_points: Vec::new(),
        }
    }
}

// ---------------------------------------------------------------------------
// HostFsStartingPointProvider
// ---------------------------------------------------------------------------

/// A [`StartingPointProvider`] backed by host filesystem snapshots.
///
/// This is the primary production implementation. It wraps a Layer 1
/// [`FsSnapshotProvider`] (ZFS, Btrfs, AgentFS, or Git) and adds
/// repository + commit + build lifecycle semantics.
///
/// Metadata is currently stored in an in-memory map. M7 will replace
/// this with SQLite persistence for cross-restart durability.
pub struct HostFsStartingPointProvider {
    /// The Layer 1 filesystem snapshot provider.
    fs_provider: Box<dyn FsSnapshotProvider>,
    /// In-memory metadata store. Maps starting point IDs to their metadata.
    /// Will be replaced by SQLite in M7.
    state: Arc<Mutex<HostFsState>>,
    /// Monotonic counter for generating unique starting point IDs.
    /// Lives outside the Mutex to allow lock-free ID generation.
    next_id: AtomicU64,
}

impl HostFsStartingPointProvider {
    /// Create a new `HostFsStartingPointProvider` wrapping the given Layer 1 provider.
    ///
    /// The provider starts with an empty metadata store and an ID counter at 1.
    pub fn new(fs_provider: Box<dyn FsSnapshotProvider>) -> Self {
        Self {
            fs_provider,
            state: Arc::new(Mutex::new(HostFsState::new())),
            next_id: AtomicU64::new(1),
        }
    }

    fn internal_branch_mode(&self) -> WorkingCopyMode {
        match self.fs_provider.kind() {
            SnapshotProviderKind::Git => WorkingCopyMode::Worktree,
            _ => WorkingCopyMode::CowOverlay,
        }
    }

    /// Generate the next unique starting point ID.
    ///
    /// Include wall-clock nanoseconds so IDs remain collision-resistant across
    /// separate CLI processes once starting-point metadata is persisted.
    fn next_id(&self) -> StartingPointId {
        let n = self.next_id.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or_default();
        StartingPointId::new(format!("sp-host-{nanos:x}-{n}"))
    }

    /// Insert a starting point into the in-memory store and return a clone.
    fn insert(&self, sp: StartingPoint) -> Result<StartingPoint> {
        let mut state = self.state.lock().map_err(|e| anyhow::anyhow!("lock poisoned: {e}"))?;
        state.starting_points.push(sp.clone());
        Ok(sp)
    }

    fn clean_clone_for_commit(
        &self,
        repo_url: &str,
        commit: &str,
    ) -> Result<Option<StartingPoint>> {
        let state = self.state.lock().map_err(|e| anyhow::anyhow!("lock poisoned: {e}"))?;
        let mut matched: Vec<&StartingPoint> = state
            .starting_points
            .iter()
            .filter(|sp| {
                sp.repo_url == repo_url
                    && sp.base_commit == commit
                    && sp.kind == StartingPointKind::CleanClone
            })
            .collect();
        matched.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        Ok(matched.first().cloned().cloned())
    }

    fn best_incremental_clean_build(
        &self,
        repo_url: &str,
        commit: &str,
        repo_path: &Path,
    ) -> Result<Option<StartingPoint>> {
        let candidates: Vec<StartingPoint> = {
            let state = self.state.lock().map_err(|e| anyhow::anyhow!("lock poisoned: {e}"))?;
            state
                .starting_points
                .iter()
                .filter(|sp| sp.repo_url == repo_url && sp.kind == StartingPointKind::CleanBuild)
                .cloned()
                .collect()
        };

        let mut best: Option<(u64, chrono::DateTime<chrono::Utc>, StartingPoint)> = None;
        for candidate in candidates {
            let Some(distance) =
                commit_distance_if_ancestor(repo_path, &candidate.base_commit, commit)?
            else {
                continue;
            };
            let replace = match &best {
                None => true,
                Some((best_distance, best_created_at, _)) => {
                    distance < *best_distance
                        || (distance == *best_distance && candidate.created_at > *best_created_at)
                }
            };
            if replace {
                best = Some((distance, candidate.created_at, candidate));
            }
        }

        Ok(best.map(|(_, _, sp)| sp))
    }
}

// ---------------------------------------------------------------------------
// Type mapping: Layer 1 (FsSnapshotProvider) <-> Layer 2 (StartingPointProvider)
// ---------------------------------------------------------------------------

/// Convert a Layer 1 [`SnapshotRef`] to a Layer 2 [`StartingPoint`].
///
/// Used when creating starting points from filesystem snapshots. The caller
/// must supply the repository URL, commit hash, and kind because these are
/// Layer 2 concepts that do not exist in the Layer 1 snapshot model.
///
/// The generated [`StartingPointId`] is derived from the snapshot's opaque
/// `id` field with a `sp-` prefix to make the provenance clear.
fn snapshot_ref_to_starting_point(
    id: StartingPointId,
    snap: &SnapshotRef,
    repo_url: &str,
    commit: &str,
    kind: StartingPointKind,
) -> StartingPoint {
    let created_at = chrono::Utc::now();
    StartingPoint {
        id,
        kind,
        repo_url: repo_url.to_owned(),
        base_commit: commit.to_owned(),
        working_copy_patch: None,
        storage: StorageBackend::FsSnapshot {
            snapshot_id: snap.id.clone(),
            provider_kind: snap.provider.clone(),
            snapshot_meta: snap.meta.clone(),
        },
        artifact: Some(StartingPointArtifact::filesystem_snapshot(
            snap.id.clone(),
            snap.provider.clone(),
            &snap.meta,
            commit.to_owned(),
            0,
            Duration::ZERO,
            created_at,
        )),
        created_at,
        // Disk usage is not known at creation time; will be populated
        // by Layer 1 queries in a future milestone.
        disk_usage_bytes: 0,
        creation_duration: Duration::ZERO,
        last_used_at: None,
        use_count: 0,
    }
}

/// Extract the Layer 1 snapshot ID from a Layer 2 [`StartingPoint`].
///
/// Returns the `snapshot_id` stored in the [`StorageBackend::FsSnapshot`]
/// variant. Panics if the storage backend is not `FsSnapshot` — this is an
/// internal invariant: `HostFsStartingPointProvider` only creates starting
/// points with `FsSnapshot` storage.
fn starting_point_snapshot_id(sp: &StartingPoint) -> &str {
    match &sp.storage {
        StorageBackend::FsSnapshot { snapshot_id, .. } => snapshot_id,
    }
}

/// Reconstruct a Layer 1 [`SnapshotRef`] from a [`StartingPoint`]'s storage
/// metadata.
///
/// This is the inverse of the metadata stored by `snapshot_ref_to_starting_point`
/// and the inline `StorageBackend::FsSnapshot` construction in the `create_*`
/// methods. The `snapshot_meta` field carries provider-specific metadata
/// (e.g. the Git provider's `shadow_repo` path) that is required to perform
/// `branch_from_snapshot()`.
fn reconstruct_snapshot_ref(sp: &StartingPoint) -> SnapshotRef {
    match &sp.storage {
        StorageBackend::FsSnapshot {
            snapshot_id,
            provider_kind,
            snapshot_meta,
        } => SnapshotRef {
            id: snapshot_id.clone(),
            label: None,
            provider: provider_kind.clone(),
            meta: snapshot_meta.clone(),
        },
    }
}

// ---------------------------------------------------------------------------
// StartingPointProvider implementation
// ---------------------------------------------------------------------------

#[async_trait]
impl StartingPointProvider for HostFsStartingPointProvider {
    // -----------------------------------------------------------------
    // Read-only operations
    // -----------------------------------------------------------------

    async fn list(&self, repo_url: &str) -> Result<Vec<StartingPoint>> {
        let state = self.state.lock().map_err(|e| anyhow::anyhow!("lock poisoned: {e}"))?;

        let mut matched: Vec<StartingPoint> = state
            .starting_points
            .iter()
            .filter(|sp| sp.repo_url == repo_url)
            .cloned()
            .collect();

        // Newest first, as specified by the trait contract.
        matched.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        Ok(matched)
    }

    async fn find(
        &self,
        repo_url: &str,
        commit: &str,
        kind: Option<StartingPointKind>,
    ) -> Result<Option<StartingPoint>> {
        let state = self.state.lock().map_err(|e| anyhow::anyhow!("lock poisoned: {e}"))?;

        let mut matched: Vec<&StartingPoint> = state
            .starting_points
            .iter()
            .filter(|sp| sp.repo_url == repo_url && sp.base_commit == commit)
            .filter(|sp| kind.is_none_or(|k| sp.kind == k))
            .collect();

        // Return the newest match.
        matched.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        Ok(matched.first().cloned().cloned())
    }

    async fn get(&self, id: &StartingPointId) -> Result<StartingPoint> {
        let state = self.state.lock().map_err(|e| anyhow::anyhow!("lock poisoned: {e}"))?;

        state
            .starting_points
            .iter()
            .find(|sp| sp.id == *id)
            .cloned()
            .context(format!("starting point not found: {id}"))
    }

    async fn storage_stats(&self) -> Result<StorageStats> {
        let state = self.state.lock().map_err(|e| anyhow::anyhow!("lock poisoned: {e}"))?;

        let total_size_bytes: u64 =
            state.starting_points.iter().map(|sp| sp.disk_usage_bytes).sum();
        let starting_point_count = state.starting_points.len() as u64;

        // Oldest age: difference between now and the earliest created_at.
        let oldest_age = state
            .starting_points
            .iter()
            .map(|sp| sp.created_at)
            .min()
            .map(|oldest| chrono::Utc::now() - oldest);

        // Per-repository breakdown.
        let mut per_repo_map = std::collections::HashMap::<String, (u64, u64)>::new();
        for sp in state.starting_points.iter() {
            let entry = per_repo_map.entry(sp.repo_url.clone()).or_default();
            entry.0 += sp.disk_usage_bytes;
            entry.1 += 1;
        }

        let per_repo = per_repo_map
            .into_iter()
            .map(|(repo_url, (size_bytes, count))| {
                ah_domain_types::starting_point::RepoStorageStats {
                    repo_url,
                    size_bytes,
                    count,
                }
            })
            .collect();

        Ok(StorageStats {
            total_size_bytes,
            starting_point_count,
            oldest_age,
            per_repo,
        })
    }

    // -----------------------------------------------------------------
    // Mutating operations (M4 partial scope — metadata-level only)
    // -----------------------------------------------------------------

    /// Create a clean clone starting point.
    ///
    /// Interprets `repo_url` as a local path to a git repository.
    /// Creates a writable workspace, checks out the specified commit,
    /// removes all untracked files and build artifacts, snapshots the
    /// clean state, and cleans up the temporary workspace.
    async fn create_clean_clone(&self, repo_url: &str, commit: &str) -> Result<StartingPoint> {
        let start = std::time::Instant::now();
        let id = self.next_id();
        let repo_path = std::path::Path::new(repo_url);

        // Step 1: Create a writable workspace from the repository.
        let workspace = self
            .fs_provider
            .prepare_writable_workspace(repo_path, WorkingCopyMode::Isolated)
            .map_err(|e| anyhow::anyhow!("failed to create workspace from {repo_url}: {e}"))?;

        // Step 2: Checkout the specified commit in the workspace. AgentFS and
        // other CoW providers often prepare a branch that is already at the
        // requested HEAD; skip the no-op checkout in that common case to avoid
        // expensive metadata churn through FUSE/FSKit.
        if let Err(error) = checkout_workspace_commit(&workspace.exec_path, commit) {
            let _ = self.fs_provider.cleanup(&workspace.cleanup_token);
            return Err(error.context(format!("git checkout failed for commit {commit}")));
        }

        // Step 3: Remove all untracked files and build artifacts.
        if let Err(error) = clean_workspace(&workspace.exec_path) {
            let _ = self.fs_provider.cleanup(&workspace.cleanup_token);
            return Err(error.context("git clean failed"));
        }

        // Step 4: Snapshot the clean workspace state.
        let snap = self
            .fs_provider
            .snapshot_now(&workspace, Some(&format!("clean-clone-{}", id.as_str())))
            .map_err(|e| {
                let _ = self.fs_provider.cleanup(&workspace.cleanup_token);
                anyhow::anyhow!("failed to snapshot clean clone: {e}")
            })?;

        // Step 5: Clean up the temporary workspace (the snapshot persists independently).
        let _ = self.fs_provider.cleanup(&workspace.cleanup_token);

        let creation_duration = start.elapsed();
        let created_at = chrono::Utc::now();
        let sp = StartingPoint {
            id,
            kind: StartingPointKind::CleanClone,
            repo_url: repo_url.to_owned(),
            base_commit: commit.to_owned(),
            working_copy_patch: None,
            storage: StorageBackend::FsSnapshot {
                snapshot_id: snap.id.clone(),
                provider_kind: snap.provider.clone(),
                snapshot_meta: snap.meta.clone(),
            },
            artifact: Some(StartingPointArtifact::filesystem_snapshot(
                snap.id.clone(),
                snap.provider.clone(),
                &snap.meta,
                commit.to_owned(),
                0,
                creation_duration,
                created_at,
            )),
            created_at,
            disk_usage_bytes: 0,
            creation_duration,
            last_used_at: None,
            use_count: 0,
        };

        self.insert(sp)
    }

    /// Create a clean build starting point.
    ///
    /// Like `create_clean_clone`, but also runs the supplied build command
    /// after checking out the commit and cleaning the workspace. The
    /// resulting snapshot includes both the clean source and the build
    /// artifacts produced by `build_config.build_command`.
    async fn create_clean_build(
        &self,
        repo_url: &str,
        commit: &str,
        build_config: &BuildConfig,
    ) -> Result<StartingPoint> {
        let start = std::time::Instant::now();
        let id = self.next_id();
        let repo_path = std::path::Path::new(repo_url);

        let base = if let Some(clean_clone) = self.clean_clone_for_commit(repo_url, commit)? {
            clean_clone
        } else if let Some(clean_build) =
            self.best_incremental_clean_build(repo_url, commit, repo_path)?
        {
            clean_build
        } else {
            self.create_clean_clone(repo_url, commit).await?
        };

        let base_snapshot = reconstruct_snapshot_ref(&base);
        let workspace = self
            .fs_provider
            .branch_from_snapshot(&base_snapshot, self.internal_branch_mode())
            .map_err(|e| {
                anyhow::anyhow!(
                    "failed to branch clean build workspace from starting point {}: {e}",
                    base.id
                )
            })?;

        // Checkout the specified commit.
        if let Err(error) = checkout_workspace_commit(&workspace.exec_path, commit) {
            let _ = self.fs_provider.cleanup(&workspace.cleanup_token);
            return Err(error.context(format!("git checkout failed for commit {commit}")));
        }

        // Run the build command (if non-empty).
        if !build_config.build_command.is_empty() {
            let mut cmd = std::process::Command::new("sh");
            cmd.args(["-c", &build_config.build_command])
                .current_dir(&workspace.exec_path)
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped());

            // Apply build environment variables.
            for (key, value) in &build_config.env {
                cmd.env(key, value);
            }

            let build_output = cmd.output().context("failed to run build command")?;

            if !build_output.status.success() {
                let stderr = String::from_utf8_lossy(&build_output.stderr);
                let _ = self.fs_provider.cleanup(&workspace.cleanup_token);
                bail!("build command failed: {stderr}");
            }
        }

        // Snapshot the post-build workspace state.
        let snap = self
            .fs_provider
            .snapshot_now_with_options(
                &workspace,
                Some(&format!("clean-build-{}", id.as_str())),
                SnapshotOptions::all_files(),
            )
            .map_err(|e| {
                let _ = self.fs_provider.cleanup(&workspace.cleanup_token);
                anyhow::anyhow!("failed to snapshot clean build: {e}")
            })?;

        // Clean up the temporary workspace.
        let _ = self.fs_provider.cleanup(&workspace.cleanup_token);

        let creation_duration = start.elapsed();
        let created_at = chrono::Utc::now();
        let sp = StartingPoint {
            id,
            kind: StartingPointKind::CleanBuild,
            repo_url: repo_url.to_owned(),
            base_commit: commit.to_owned(),
            working_copy_patch: None,
            storage: StorageBackend::FsSnapshot {
                snapshot_id: snap.id.clone(),
                provider_kind: snap.provider.clone(),
                snapshot_meta: snap.meta.clone(),
            },
            artifact: Some(StartingPointArtifact::filesystem_snapshot(
                snap.id.clone(),
                snap.provider.clone(),
                &snap.meta,
                commit.to_owned(),
                0,
                creation_duration,
                created_at,
            )),
            created_at,
            disk_usage_bytes: 0,
            creation_duration,
            last_used_at: None,
            use_count: 0,
        };

        self.insert(sp)
    }

    /// Capture a dirty starting point (M4: metadata-level only).
    ///
    /// In M4, this creates a `StartingPoint` with `kind = Dirty` by
    /// snapshotting the given workspace via the Layer 1 provider. This is
    /// the one mutating operation that CAN delegate to the real filesystem
    /// provider in M4, since it only needs `snapshot_now()`.
    async fn capture_dirty(&self, workspace: &PreparedWorkspace) -> Result<StartingPoint> {
        let id = self.next_id();

        // Delegate to Layer 1 to take a real snapshot of the workspace.
        let snap = self
            .fs_provider
            .snapshot_now(workspace, Some(&format!("dirty-{}", id.as_str())))
            .map_err(|e| anyhow::anyhow!("failed to snapshot workspace: {e}"))?;

        // Derive repo_url from the workspace path (best effort in M4).
        let repo_url = workspace.exec_path.display().to_string();
        let commit = "dirty-capture";

        let sp =
            snapshot_ref_to_starting_point(id, &snap, &repo_url, commit, StartingPointKind::Dirty);

        self.insert(sp)
    }

    /// Prepare a workspace from a starting point for agent execution.
    ///
    /// Delegates to the Layer 1 provider's `branch_from_snapshot()` to
    /// create a new writable branch from the starting point's backing
    /// snapshot. Returns an error if the starting point is not found or
    /// if the snapshot no longer exists.
    async fn prepare_workspace(
        &self,
        starting_point: &StartingPoint,
        working_copy_mode: WorkingCopyMode,
    ) -> Result<PreparedWorkspace> {
        // Verify the starting point exists in our metadata store.
        let _sp = self.get(&starting_point.id).await?;

        // Reconstruct the full SnapshotRef (including provider-specific
        // metadata such as the Git shadow repo path) from the stored
        // starting point metadata.
        let snap = reconstruct_snapshot_ref(starting_point);

        // Delegate to Layer 1.
        let workspace = self
            .fs_provider
            .branch_from_snapshot(&snap, working_copy_mode)
            .map_err(|e| anyhow::anyhow!("failed to branch from snapshot: {e}"))?;

        Ok(workspace)
    }

    async fn cleanup_workspace(&self, workspace: &PreparedWorkspace) -> Result<()> {
        self.fs_provider.cleanup(&workspace.cleanup_token).map_err(|error| {
            anyhow::anyhow!(
                "failed to clean prepared workspace {} with provider {:?}: {error}",
                workspace.exec_path.display(),
                workspace.provider
            )
        })
    }

    /// Delete a starting point and reclaim storage.
    ///
    /// Removes the starting point from the in-memory metadata store and
    /// performs best-effort Layer 1 cleanup to reclaim the backing
    /// snapshot's resources.
    async fn delete(&self, id: &StartingPointId) -> Result<()> {
        let sp_to_delete;
        {
            let mut state = self.state.lock().map_err(|e| anyhow::anyhow!("lock poisoned: {e}"))?;

            let original_len = state.starting_points.len();

            // Find the starting point before removing it so we can clean up Layer 1.
            sp_to_delete = state.starting_points.iter().find(|sp| sp.id == *id).cloned();

            state.starting_points.retain(|sp| sp.id != *id);

            if state.starting_points.len() == original_len {
                bail!("starting point not found: {id}");
            }
            // Drop the lock before Layer 1 cleanup (which may be slow).
        }

        // Best-effort Layer 1 cleanup. The snapshot_id serves as the
        // cleanup token for most providers.
        if let Some(sp) = sp_to_delete {
            let snap_id = starting_point_snapshot_id(&sp);
            if let Err(e) = self.fs_provider.cleanup(snap_id) {
                tracing::warn!(
                    starting_point_id = %id,
                    snapshot_id = %snap_id,
                    error = %e,
                    "failed to clean up Layer 1 snapshot (best-effort)"
                );
            }
        }

        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::io::Write;

    use ah_domain_types::fs_snapshots::SnapshotProviderKind;

    #[cfg(unix)]
    struct EnvVarGuard {
        key: &'static str,
        previous: Option<std::ffi::OsString>,
    }

    #[cfg(unix)]
    impl EnvVarGuard {
        fn set_path(key: &'static str, value: &std::path::Path) -> Self {
            let previous = std::env::var_os(key);
            std::env::set_var(key, value);
            Self { key, previous }
        }

        fn set_os(key: &'static str, value: std::ffi::OsString) -> Self {
            let previous = std::env::var_os(key);
            std::env::set_var(key, value);
            Self { key, previous }
        }
    }

    #[cfg(unix)]
    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            if let Some(previous) = &self.previous {
                std::env::set_var(self.key, previous);
            } else {
                std::env::remove_var(self.key);
            }
        }
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::serial(host_fs_git_path)]
    fn checkout_workspace_commit_terminates_git_options_before_commit() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().expect("tempdir");
        let fake_bin = temp.path().join("bin");
        std::fs::create_dir_all(&fake_bin).expect("create fake git bin");
        let git_path = fake_bin.join("git");
        let log_path = temp.path().join("git-argv.log");
        std::fs::write(
            &git_path,
            r#"#!/bin/sh
printf '%s' "$#" >> "$AH_FAKE_GIT_ARGV_LOG"
for arg in "$@"; do
  printf '\t%s' "$arg" >> "$AH_FAKE_GIT_ARGV_LOG"
done
printf '\n' >> "$AH_FAKE_GIT_ARGV_LOG"
if [ "$1" = "rev-parse" ]; then
  printf 'not a revision\n' >&2
  exit 1
fi
if [ "$1" = "checkout" ]; then
  printf 'checkout must not run for an invalid attacker-controlled revision\n' >&2
  exit 2
fi
exit 1
"#,
        )
        .expect("write fake git");
        let mut permissions =
            std::fs::metadata(&git_path).expect("fake git metadata").permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&git_path, permissions).expect("chmod fake git");

        let mut path = std::ffi::OsString::from(fake_bin.as_os_str());
        path.push(":");
        path.push(std::env::var_os("PATH").unwrap_or_default());
        let _path_guard = EnvVarGuard::set_os("PATH", path);
        let _log_guard = EnvVarGuard::set_path("AH_FAKE_GIT_ARGV_LOG", &log_path);

        let error = checkout_workspace_commit(temp.path(), "--orphan=pwn")
            .expect_err("attacker-controlled option-like revision should be rejected");
        assert!(
            error.to_string().contains("rev-parse commit failed"),
            "unexpected checkout error: {error:#}"
        );

        let log = std::fs::read_to_string(&log_path).expect("read fake git argv log");
        assert!(
            log.lines()
                .any(|line| line
                    == "4\trev-parse\t--verify\t--end-of-options\t--orphan=pwn^{commit}"),
            "rev-parse must terminate options before attacker-controlled commit names; log:\n{log}"
        );
        assert!(
            !log.lines().any(|line| line.contains("\tcheckout\t")),
            "checkout must not receive attacker-controlled commit names; log:\n{log}"
        );
    }

    #[test]
    #[serial_test::serial(host_fs_git_path)]
    fn checkout_workspace_commit_detaches_at_real_commit_oid() {
        fn run_git(repo: &std::path::Path, args: &[&str], log_path: &std::path::Path) -> String {
            let output = std::process::Command::new("git")
                .args(args)
                .current_dir(repo)
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .output()
                .expect("git command should execute");

            let mut log = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(log_path)
                .expect("open git test log");
            writeln!(log, "$ git {}", args.join(" ")).expect("write git test log");
            writeln!(log, "status: {}", output.status).expect("write git test log");
            writeln!(log, "stdout:\n{}", String::from_utf8_lossy(&output.stdout))
                .expect("write git test log");
            writeln!(log, "stderr:\n{}", String::from_utf8_lossy(&output.stderr))
                .expect("write git test log");

            if !output.status.success() {
                let size =
                    std::fs::metadata(log_path).map(|metadata| metadata.len()).unwrap_or_default();
                panic!(
                    "git {} failed; log: {} ({} bytes)",
                    args.join(" "),
                    log_path.display(),
                    size
                );
            }

            String::from_utf8(output.stdout).expect("git stdout should be utf-8")
        }

        let temp = tempfile::tempdir().expect("tempdir");
        let log_dir = tempfile::tempdir().expect("git test log dir");
        let repo = temp.path();
        let log_path = log_dir.path().join("checkout-real-commit-git.log");

        run_git(repo, &["init"], &log_path);
        run_git(repo, &["config", "user.email", "test@test.com"], &log_path);
        run_git(repo, &["config", "user.name", "Test"], &log_path);
        run_git(repo, &["config", "commit.gpgSign", "false"], &log_path);

        std::fs::write(repo.join("src.txt"), "commit a\n").expect("write commit A file");
        run_git(repo, &["add", "."], &log_path);
        run_git(repo, &["commit", "-m", "commit A"], &log_path);
        let commit_a = run_git(repo, &["rev-parse", "HEAD"], &log_path).trim().to_owned();

        std::fs::write(repo.join("src.txt"), "commit b\n").expect("write commit B file");
        run_git(repo, &["commit", "-am", "commit B"], &log_path);
        let commit_b = run_git(repo, &["rev-parse", "HEAD"], &log_path).trim().to_owned();

        checkout_workspace_commit(repo, &commit_a).expect("checkout commit A");
        assert_eq!(
            run_git(repo, &["rev-parse", "HEAD"], &log_path).trim(),
            commit_a
        );
        assert_eq!(
            std::fs::read_to_string(repo.join("src.txt")).expect("read commit A file"),
            "commit a\n"
        );

        checkout_workspace_commit(repo, &commit_b).expect("checkout commit B");
        assert_eq!(
            run_git(repo, &["rev-parse", "HEAD"], &log_path).trim(),
            commit_b
        );
        assert_eq!(
            std::fs::read_to_string(repo.join("src.txt")).expect("read commit B file"),
            "commit b\n"
        );
        assert_eq!(
            run_git(repo, &["branch", "--show-current"], &log_path).trim(),
            "",
            "checkout should leave the workspace detached"
        );
    }

    /// Verify that `starting_point_snapshot_id` correctly extracts the
    /// snapshot ID from a `StorageBackend::FsSnapshot` variant.
    #[test]
    fn test_starting_point_snapshot_id_extraction() {
        let sp = StartingPoint {
            id: StartingPointId::new("sp-test-1"),
            kind: StartingPointKind::CleanClone,
            repo_url: "https://github.com/example/repo".to_string(),
            base_commit: "abc123".to_string(),
            working_copy_patch: None,
            storage: StorageBackend::FsSnapshot {
                snapshot_id: "snap-42".to_string(),
                provider_kind: SnapshotProviderKind::Git,
                snapshot_meta: HashMap::new(),
            },
            artifact: None,
            created_at: chrono::Utc::now(),
            disk_usage_bytes: 0,
            creation_duration: Duration::ZERO,
            last_used_at: None,
            use_count: 0,
        };

        assert_eq!(starting_point_snapshot_id(&sp), "snap-42");
    }

    /// Verify that `snapshot_ref_to_starting_point` maps all fields correctly.
    #[test]
    fn test_snapshot_ref_to_starting_point_mapping() {
        let snap = SnapshotRef {
            id: "snap-original-123".to_string(),
            label: Some("test label".to_string()),
            provider: SnapshotProviderKind::Btrfs,
            meta: std::collections::HashMap::new(),
        };

        let id = StartingPointId::new("sp-mapped-1");
        let sp = snapshot_ref_to_starting_point(
            id.clone(),
            &snap,
            "https://github.com/test/repo",
            "deadbeef",
            StartingPointKind::CleanBuild,
        );

        assert_eq!(sp.id, id);
        assert_eq!(sp.kind, StartingPointKind::CleanBuild);
        assert_eq!(sp.repo_url, "https://github.com/test/repo");
        assert_eq!(sp.base_commit, "deadbeef");
        assert!(sp.working_copy_patch.is_none());
        assert_eq!(sp.disk_usage_bytes, 0);
        assert_eq!(sp.creation_duration, Duration::ZERO);

        // Verify storage backend references the original snapshot.
        match &sp.storage {
            StorageBackend::FsSnapshot {
                snapshot_id,
                provider_kind,
                snapshot_meta,
            } => {
                assert_eq!(snapshot_id, "snap-original-123");
                assert_eq!(*provider_kind, SnapshotProviderKind::Btrfs);
                assert!(
                    snapshot_meta.is_empty(),
                    "empty meta should round-trip as empty"
                );
            }
        }

        // Verify the round-trip: extracting the snapshot ID from the
        // created starting point yields the original snapshot's ID.
        assert_eq!(starting_point_snapshot_id(&sp), "snap-original-123");
    }
}
