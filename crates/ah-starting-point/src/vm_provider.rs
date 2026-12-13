// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! VM-backed `StartingPointProvider` implementation (M29).
//!
//! [`VmStartingPointProvider`] is the third production implementation of
//! the [`StartingPointProvider`] trait, alongside
//! [`HostFsStartingPointProvider`](crate::host_fs::HostFsStartingPointProvider)
//! and the in-memory test provider. It treats a long-lived VM as a
//! first-class execution environment: every starting point is materialised
//! *inside the guest*, using an in-VM `FsSnapshotProvider`
//! (ZFS / Btrfs / AgentHarborFS / Git) for the underlying snapshot work, and an
//! `ah-vm::VmOrchestrator` for the VM lifecycle (start/stop/exec/snapshot).
//!
//! # Lifecycle (per `specs/Session-Starting-Points.md`)
//!
//! - **Bootstrap.** Create an `FsSnapshot` at commit *X* inside the VM,
//!   run the project's build inside the VM, and snapshot the result as
//!   the *clean build* starting point.
//! - **Per-task.** Branch from the clean build snapshot into a writable
//!   overlay inside the VM, hand it to the agent, then roll back on
//!   completion.
//! - **Cross-commit.** Take an incremental build from the prior clean
//!   snapshot when commits *X* and *Y* share enough state; fall back to
//!   a fresh clean clone if the caller requests a full rebuild.
//!
//! # Layering
//!
//! ```text
//! VmStartingPointProvider                       (this crate; M29)
//!   ├── VmOrchestrator        (ah-vm; M17)      → host VM lifecycle
//!   └── FsSnapshotProvider    (ah-fs-snapshots) → in-guest snapshots
//!                                                  (ZFS / Btrfs /
//!                                                   AgentHarborFS / Git)
//! ```
//!
//! # Linkage to `SessionMoment`s
//!
//! Each starting point produced by this provider records the resulting
//! snapshot ID in its [`StorageBackend::FsSnapshot`] entry. Higher layers
//! ([`ah-rest-server`]) link the same snapshot ID to a
//! [`SessionMoment`](ah_rest_api_contract::SessionMoment), giving
//! time-travel replay: re-materialising the moment is equivalent to
//! re-branching from the recorded snapshot inside the same VM (or a
//! VM cloned from the same image).
//!
//! # Ownership (SEC-693)
//!
//! One VM hosts the starting points of every session that runs in it, so a
//! provider instance is the handle of one [`StartingPointOwner`] (a session
//! or a user), and [`VmStartingPointProvider::for_owner`] opens another
//! owner's handle on the same VM. Each starting point is recorded with the
//! owner whose handle created it, and every use (`get`, `list`, `find`,
//! `storage_stats`, `prepare_workspace`, `delete`) compares that owner with
//! the handle's: another owner's starting point is treated as absent, even
//! when the caller presents its exact id and metadata. Starting-point ids are
//! random, not sequential, so one cannot be guessed from another, and two
//! provider instances for one VM never issue the same id.
//!
//! # Cross-backend support
//!
//! The same provider works against every Layer 1 backend. The choice of
//! backend is made *inside the VM*, not in this layer:
//! - `ZFS` — primary backend on Alpine+ZFS Linux VMs (per M21).
//! - `Btrfs` — Linux VMs that ship Btrfs.
//! - `AgentHarborFS` — cross-OS option (macOS / Windows guests via FSKit/WinFsp).
//! - `Git` — universal fallback when no CoW filesystem is available.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_domain_types::fs_snapshots::{SnapshotProviderKind, WorkingCopyMode};
use ah_domain_types::starting_point::{
    BuildConfig, StartingPoint, StartingPointArtifact, StartingPointId, StartingPointKind,
    StorageBackend, StorageStats,
};
use ah_fs_snapshots_traits::{FsSnapshotProvider, PreparedWorkspace, SnapshotRef};
use anyhow::{Context, Result};
use async_trait::async_trait;

use crate::provider::StartingPointProvider;

/// Identifier for the VM that hosts an in-guest provider. Opaque string
/// chosen to avoid a hard dependency on `ah-vm::VmId` (which is just a
/// `String` alias today, but may grow).
pub type GuestVmId = String;

/// The session or user a VM's starting points belong to (SEC-693).
///
/// Opaque. The layer that knows who is calling (the session's executor)
/// names it when it opens a handle with [`VmStartingPointProvider::new`] or
/// [`VmStartingPointProvider::for_owner`]; this crate never derives it from
/// the starting-point metadata a caller presents.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct StartingPointOwner(String);

impl StartingPointOwner {
    /// Name an owner.
    pub fn new(owner: impl Into<String>) -> Self {
        Self(owner.into())
    }

    /// The owner's name.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for StartingPointOwner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Reference to a snapshot that lives *inside* a specific VM.
///
/// VM snapshots and in-guest filesystem snapshots have distinct
/// lifecycles: the FS snapshot ID is meaningful only as long as the
/// hosting VM exists. Recording both halves on every starting point
/// keeps the cross-commit / time-travel paths able to detect when the
/// underlying VM has been recycled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmSnapshotRef {
    /// Identifier of the VM that owns the snapshot.
    pub vm_id: GuestVmId,
    /// Opaque identifier of the snapshot inside the VM.
    pub fs_snapshot_id: String,
    /// Provider kind the in-guest snapshot was created by.
    pub provider_kind: SnapshotProviderKind,
    /// Optional VM-level checkpoint name (`VmOrchestrator::snapshot`)
    /// taken alongside the FS snapshot. Used for full-VM rollback.
    pub vm_checkpoint: Option<String>,
}

/// Lightweight build outcome returned by a `BuildRunner` so the provider
/// can record stats on the produced [`StartingPoint`].
#[derive(Debug, Clone)]
pub struct BuildOutcome {
    /// Duration of the build step.
    pub duration: Duration,
    /// Estimated disk usage delta in bytes (0 if not tracked).
    pub disk_usage_bytes: u64,
}

/// In-guest build executor.
///
/// The provider delegates the actual `build_command` invocation to a
/// `BuildRunner` so callers can wire it to `VmOrchestrator::exec` in
/// production and to a stub in tests without dragging `ah-vm` into this
/// crate's public dependencies.
pub trait BuildRunner: Send + Sync {
    /// Run the build inside the VM and return the outcome.
    fn run_build(&self, vm_id: &GuestVmId, build: &BuildConfig) -> Result<BuildOutcome>;
}

/// A trivial `BuildRunner` that reports a synthetic outcome without
/// touching any VM. Used by the M29 integration tests and as a default
/// for environments without a connected VM orchestrator.
pub struct StubBuildRunner {
    /// Duration to report on every build.
    pub duration: Duration,
}

impl Default for StubBuildRunner {
    fn default() -> Self {
        Self {
            duration: Duration::from_millis(0),
        }
    }
}

impl BuildRunner for StubBuildRunner {
    fn run_build(&self, _vm_id: &GuestVmId, _build: &BuildConfig) -> Result<BuildOutcome> {
        Ok(BuildOutcome {
            duration: self.duration,
            disk_usage_bytes: 0,
        })
    }
}

/// VM-backed starting-point provider.
///
/// Holds:
/// - The target VM's identifier (passed to the build runner for routing).
/// - The owner (session or user) this handle acts for; see the module's
///   "Ownership" section (SEC-693).
/// - An in-guest [`FsSnapshotProvider`] used for all snapshot work.
/// - A [`BuildRunner`] used to invoke project builds inside the VM.
/// - An in-memory metadata store keyed by `StartingPointId` so calls are
///   idempotent within a process; durable storage lives in the host-side
///   service that owns the provider.
pub struct VmStartingPointProvider {
    /// Opaque identifier for the hosting VM.
    pub vm_id: GuestVmId,
    /// In-guest filesystem snapshot provider.
    pub fs: Arc<dyn FsSnapshotProvider>,
    /// In-guest build runner.
    pub build_runner: Arc<dyn BuildRunner>,
    /// The session or user this handle records and sees starting points
    /// for (SEC-693).
    owner: StartingPointOwner,
    /// In-memory metadata store of the VM's materialised starting points,
    /// each with its owner. Shared by every owner's handle on this VM.
    records: Arc<Mutex<HashMap<StartingPointId, OwnedStartingPoint>>>,
}

/// A recorded starting point and the owner whose handle created it.
#[derive(Debug, Clone)]
struct OwnedStartingPoint {
    owner: StartingPointOwner,
    starting_point: StartingPoint,
}

impl VmStartingPointProvider {
    /// Create a new VM-backed provider: `owner`'s handle on a VM whose
    /// starting points nothing has recorded yet. Other sessions of the same
    /// VM get their handles from [`Self::for_owner`].
    pub fn new(
        vm_id: impl Into<GuestVmId>,
        owner: StartingPointOwner,
        fs: Arc<dyn FsSnapshotProvider>,
        build_runner: Arc<dyn BuildRunner>,
    ) -> Self {
        Self {
            vm_id: vm_id.into(),
            fs,
            build_runner,
            owner,
            records: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Convenience constructor wiring the [`StubBuildRunner`].
    pub fn with_stub_build_runner(
        vm_id: impl Into<GuestVmId>,
        owner: StartingPointOwner,
        fs: Arc<dyn FsSnapshotProvider>,
    ) -> Self {
        Self::new(vm_id, owner, fs, Arc::new(StubBuildRunner::default()))
    }

    /// Another owner's handle on the same VM (SEC-693).
    ///
    /// It shares this VM's records, in-guest filesystem and build runner,
    /// and records and sees only `owner`'s starting points: neither handle
    /// can get, list, find, branch or delete what the other created.
    #[must_use]
    pub fn for_owner(&self, owner: StartingPointOwner) -> Self {
        Self {
            vm_id: self.vm_id.clone(),
            fs: Arc::clone(&self.fs),
            build_runner: Arc::clone(&self.build_runner),
            owner,
            records: Arc::clone(&self.records),
        }
    }

    /// The owner this handle acts for.
    pub fn owner(&self) -> &StartingPointOwner {
        &self.owner
    }

    /// A fresh starting-point id, random rather than sequential (SEC-693):
    /// an id says nothing about the ids issued before or after it, so one
    /// session cannot guess another's, and two provider instances for one
    /// VM (two host processes, say) never issue the same id.
    fn next_starting_point_id(&self, prefix: &str) -> StartingPointId {
        StartingPointId(format!(
            "{prefix}-{}-{}",
            self.vm_id,
            uuid::Uuid::new_v4().simple()
        ))
    }

    /// Record `sp` as this handle's owner's. An id already recorded (for
    /// any owner) is refused rather than overwritten, so no record can
    /// change hands; with random ids that takes a forged id.
    fn record(&self, sp: StartingPoint) -> Result<()> {
        let mut guard = self.records.lock().expect("records mutex poisoned");
        if guard.contains_key(&sp.id) {
            anyhow::bail!(
                "VM '{}' already recorded starting point {}",
                self.vm_id,
                sp.id
            );
        }
        guard.insert(
            sp.id.clone(),
            OwnedStartingPoint {
                owner: self.owner.clone(),
                starting_point: sp,
            },
        );
        Ok(())
    }

    /// This handle's own record of `id`: `None` when the VM holds no such
    /// starting point, and when it holds another owner's (SEC-693), so a
    /// caller cannot tell the two apart.
    fn own_record(&self, id: &StartingPointId) -> Option<StartingPoint> {
        let guard = self.records.lock().expect("records mutex poisoned");
        guard
            .get(id)
            .filter(|record| record.owner == self.owner)
            .map(|record| record.starting_point.clone())
    }

    /// Copies of this handle's own records, in no particular order.
    fn own_records(&self) -> Vec<StartingPoint> {
        let guard = self.records.lock().expect("records mutex poisoned");
        guard
            .values()
            .filter(|record| record.owner == self.owner)
            .map(|record| record.starting_point.clone())
            .collect()
    }

    /// Take an in-VM snapshot and wrap it as a [`VmSnapshotRef`].
    fn snapshot_in_vm(&self, label: &str) -> Result<VmSnapshotRef> {
        // The VM provider stands in for the in-guest workspace path. The
        // FsSnapshotProvider trait's snapshot_now wants a PreparedWorkspace;
        // we synthesise one from a synthetic path inside the VM's
        // workspace mount.
        let ws = PreparedWorkspace {
            exec_path: std::path::PathBuf::from(format!("/vm/{}/workspace", self.vm_id)),
            working_copy: WorkingCopyMode::InPlace,
            provider: self.fs.kind(),
            cleanup_token: format!("vm-{}-{}", self.vm_id, label),
        };
        let snap =
            self.fs.snapshot_now(&ws, Some(label)).context("in-guest snapshot_now failed")?;
        Ok(VmSnapshotRef {
            vm_id: self.vm_id.clone(),
            fs_snapshot_id: snap.id,
            provider_kind: self.fs.kind(),
            vm_checkpoint: None,
        })
    }

    /// Materialise a starting point of the requested kind.
    ///
    /// Called by both `create_clean_clone` and `create_clean_build` so
    /// the metadata recording path is shared. `commit` is the VCS commit
    /// the starting point was bootstrapped from. For clean builds, the
    /// build is run via [`BuildRunner::run_build`] before the snapshot is
    /// taken so the resulting snapshot includes build artefacts.
    ///
    /// The recorded creation time counts the build step once. A runner
    /// that blocks for the build (the production wiring to
    /// `VmOrchestrator::exec`) is already in the wall clock measured around
    /// it; one that only reports a duration (an in-guest build it does not
    /// wait for, or [`StubBuildRunner`]) is not. So the build step is the
    /// longer of the two measures of the same interval, and the rest of
    /// the creation time is the wall clock after it.
    fn materialise(
        &self,
        kind: StartingPointKind,
        repo_url: &str,
        commit: &str,
        build: Option<&BuildConfig>,
    ) -> Result<StartingPoint> {
        let build_started = std::time::Instant::now();
        let (build_step, disk) = if let Some(build) = build {
            let outcome = self.build_runner.run_build(&self.vm_id, build)?;
            (
                build_started.elapsed().max(outcome.duration),
                outcome.disk_usage_bytes,
            )
        } else {
            (Duration::ZERO, 0)
        };
        let after_build = std::time::Instant::now();

        let label = match kind {
            StartingPointKind::CleanClone => format!("clean-clone-{commit}"),
            StartingPointKind::CleanBuild => format!("clean-build-{commit}"),
            StartingPointKind::Dirty => format!("dirty-{commit}"),
        };
        let snap = self.snapshot_in_vm(&label)?;

        let id_prefix = match kind {
            StartingPointKind::CleanClone => "vmsp-clean",
            StartingPointKind::CleanBuild => "vmsp-build",
            StartingPointKind::Dirty => "vmsp-dirty",
        };

        let snapshot_meta = {
            // Stash the VM id in the opaque snapshot metadata bag so
            // higher layers can detect when a snapshot belongs to a
            // recycled VM and refuse to branch from it.
            let mut meta = HashMap::new();
            meta.insert("vm_id".to_string(), self.vm_id.clone());
            if let Some(ckpt) = snap.vm_checkpoint {
                meta.insert("vm_checkpoint".to_string(), ckpt);
            }
            meta
        };
        let storage = StorageBackend::FsSnapshot {
            snapshot_id: snap.fs_snapshot_id.clone(),
            provider_kind: snap.provider_kind.clone(),
            snapshot_meta: snapshot_meta.clone(),
        };

        let created_at = chrono::Utc::now();
        let creation_duration = build_step + after_build.elapsed();
        let sp = StartingPoint {
            id: self.next_starting_point_id(id_prefix),
            kind,
            repo_url: repo_url.to_string(),
            base_commit: commit.to_string(),
            working_copy_patch: None,
            storage,
            artifact: Some(StartingPointArtifact::filesystem_snapshot(
                snap.fs_snapshot_id,
                snap.provider_kind,
                &snapshot_meta,
                commit.to_string(),
                disk,
                creation_duration,
                created_at,
            )),
            created_at,
            disk_usage_bytes: disk,
            creation_duration,
            last_used_at: None,
            use_count: 0,
        };

        self.record(sp.clone())?;
        Ok(sp)
    }
}

#[async_trait]
impl StartingPointProvider for VmStartingPointProvider {
    async fn list(&self, repo_url: &str) -> Result<Vec<StartingPoint>> {
        let mut out: Vec<StartingPoint> =
            self.own_records().into_iter().filter(|sp| sp.repo_url == repo_url).collect();
        // Newest first, mirroring HostFsStartingPointProvider semantics.
        out.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        Ok(out)
    }

    async fn find(
        &self,
        repo_url: &str,
        commit: &str,
        kind: Option<StartingPointKind>,
    ) -> Result<Option<StartingPoint>> {
        let own = self.own_records();
        let mut candidates: Vec<&StartingPoint> = own
            .iter()
            .filter(|sp| {
                sp.repo_url == repo_url
                    && sp.base_commit == commit
                    && kind
                        .as_ref()
                        .map(|k| std::mem::discriminant(k) == std::mem::discriminant(&sp.kind))
                        .unwrap_or(true)
            })
            .collect();
        candidates.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        Ok(candidates.into_iter().next().cloned())
    }

    async fn get(&self, id: &StartingPointId) -> Result<StartingPoint> {
        self.own_record(id)
            .ok_or_else(|| anyhow::anyhow!("starting point {} not found", id))
    }

    async fn storage_stats(&self) -> Result<StorageStats> {
        let own = self.own_records();
        let total_size_bytes: u64 = own.iter().map(|sp| sp.disk_usage_bytes).sum();
        let starting_point_count = own.len() as u64;
        Ok(StorageStats {
            total_size_bytes,
            starting_point_count,
            oldest_age: None,
            per_repo: Vec::new(),
        })
    }

    async fn create_clean_clone(&self, repo_url: &str, commit: &str) -> Result<StartingPoint> {
        self.materialise(StartingPointKind::CleanClone, repo_url, commit, None)
    }

    async fn create_clean_build(
        &self,
        repo_url: &str,
        commit: &str,
        build_config: &BuildConfig,
    ) -> Result<StartingPoint> {
        self.materialise(
            StartingPointKind::CleanBuild,
            repo_url,
            commit,
            Some(build_config),
        )
    }

    async fn capture_dirty(&self, workspace: &PreparedWorkspace) -> Result<StartingPoint> {
        // The dirty path snapshots whatever the agent left in the
        // workspace; we synthesise commit metadata from the workspace
        // cleanup token so the resulting starting point is identifiable
        // even when no VCS state was provided.
        let snap = self
            .fs
            .snapshot_now(workspace, Some("dirty"))
            .context("in-guest dirty snapshot failed")?;
        let snapshot_meta = {
            let mut meta = HashMap::new();
            meta.insert("vm_id".to_string(), self.vm_id.clone());
            meta
        };
        let storage = StorageBackend::FsSnapshot {
            snapshot_id: snap.id.clone(),
            provider_kind: self.fs.kind(),
            snapshot_meta: snapshot_meta.clone(),
        };
        let created_at = chrono::Utc::now();
        let sp = StartingPoint {
            id: self.next_starting_point_id("vmsp-dirty"),
            kind: StartingPointKind::Dirty,
            repo_url: String::new(),
            base_commit: workspace.cleanup_token.clone(),
            working_copy_patch: None,
            storage,
            artifact: Some(StartingPointArtifact::filesystem_snapshot(
                snap.id,
                self.fs.kind(),
                &snapshot_meta,
                workspace.cleanup_token.clone(),
                0,
                Duration::from_millis(0),
                created_at,
            )),
            created_at,
            disk_usage_bytes: 0,
            creation_duration: Duration::from_millis(0),
            last_used_at: None,
            use_count: 0,
        };
        self.record(sp.clone())?;
        Ok(sp)
    }

    /// Branch a writable workspace from one of this VM's starting points.
    ///
    /// The caller's copy of `starting_point` is not evidence of what it may
    /// branch (SEC-693). Its metadata can only refuse early (a copy that names
    /// another VM, or none, is never branchable here); what is branched
    /// comes from this provider's own records alone, looked up by the
    /// starting point's id among those recorded for this handle's owner, as
    /// `HostFsStartingPointProvider::prepare_workspace` looks it up in its
    /// tenant's store. Another owner's starting point is refused like one
    /// the VM never held, even presented exactly as its owner holds it.
    /// A copy whose snapshot differs from the one recorded for its id
    /// is refused rather than silently corrected, because it is either
    /// stale or forged, and a starting point the provider does not hold
    /// (never recorded, or deleted) is refused even though its metadata may
    /// name this VM.
    async fn prepare_workspace(
        &self,
        starting_point: &StartingPoint,
        working_copy_mode: WorkingCopyMode,
    ) -> Result<PreparedWorkspace> {
        let StorageBackend::FsSnapshot {
            snapshot_id: claimed_snapshot_id,
            provider_kind: claimed_provider_kind,
            snapshot_meta: claimed_meta,
        } = &starting_point.storage;
        match claimed_meta.get("vm_id") {
            Some(vm_id) if vm_id == &self.vm_id => {}
            Some(vm_id) => {
                anyhow::bail!(
                    "starting point {} belongs to VM '{}', not '{}'",
                    starting_point.id,
                    vm_id,
                    self.vm_id
                );
            }
            None => {
                anyhow::bail!(
                    "starting point {} is missing VM ownership metadata",
                    starting_point.id
                );
            }
        }

        let recorded = self.own_record(&starting_point.id).ok_or_else(|| {
            anyhow::anyhow!(
                "VM '{}' holds no starting point {} for '{}'",
                self.vm_id,
                starting_point.id,
                self.owner
            )
        })?;
        let StorageBackend::FsSnapshot {
            snapshot_id,
            provider_kind,
            snapshot_meta,
        } = &recorded.storage;
        if claimed_snapshot_id != snapshot_id || claimed_provider_kind != provider_kind {
            anyhow::bail!(
                "starting point {} names snapshot '{}' ({:?}), but VM '{}' recorded snapshot '{}' \
                 ({:?}) for it",
                starting_point.id,
                claimed_snapshot_id,
                claimed_provider_kind,
                self.vm_id,
                snapshot_id,
                provider_kind
            );
        }

        let snap_ref = SnapshotRef {
            id: snapshot_id.clone(),
            label: Some(recorded.id.0.clone()),
            provider: provider_kind.clone(),
            meta: snapshot_meta.clone(),
        };
        let ws = self
            .fs
            .branch_from_snapshot(&snap_ref, working_copy_mode)
            .context("branch_from_snapshot in VM failed")?;
        Ok(ws)
    }

    async fn cleanup_workspace(&self, workspace: &PreparedWorkspace) -> Result<()> {
        self.fs
            .cleanup(&workspace.cleanup_token)
            .context("cleanup prepared workspace in VM failed")
    }

    async fn delete(&self, id: &StartingPointId) -> Result<()> {
        let mut guard = self.records.lock().expect("records mutex poisoned");
        // Another owner's starting point is as absent as one never recorded
        // (SEC-693): it is neither deleted nor reported as existing.
        if !guard.get(id).is_some_and(|record| record.owner == self.owner) {
            anyhow::bail!("starting point {} not found", id);
        }
        guard.remove(id);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stub_provider::StubFsSnapshotProvider;

    fn session(name: &str) -> StartingPointOwner {
        StartingPointOwner::new(name)
    }

    /// Session A's handle on a fresh VM `test-vm`.
    fn build_provider() -> VmStartingPointProvider {
        let fs: Arc<dyn FsSnapshotProvider> = Arc::new(StubFsSnapshotProvider::new());
        VmStartingPointProvider::with_stub_build_runner("test-vm", session("session-a"), fs)
    }

    #[tokio::test]
    async fn clean_clone_records_storage_in_vm() {
        let provider = build_provider();
        let sp = provider.create_clean_clone("https://example/repo.git", "abc123").await.unwrap();
        assert!(matches!(sp.kind, StartingPointKind::CleanClone));
        assert_eq!(sp.repo_url, "https://example/repo.git");
        match sp.storage {
            StorageBackend::FsSnapshot { snapshot_meta, .. } => {
                assert_eq!(snapshot_meta.get("vm_id").unwrap(), "test-vm");
            }
        }
    }

    #[tokio::test]
    async fn prepare_workspace_rejects_starting_point_from_another_vm() {
        let fs: Arc<dyn FsSnapshotProvider> = Arc::new(StubFsSnapshotProvider::new());
        // One session on two VMs: only the VM differs.
        let owner =
            VmStartingPointProvider::with_stub_build_runner("owner-vm", session("s"), fs.clone());
        let attacker =
            VmStartingPointProvider::with_stub_build_runner("attacker-vm", session("s"), fs);

        let sp = owner.create_clean_clone("https://example/repo.git", "abc123").await.unwrap();
        let err = attacker
            .prepare_workspace(&sp, WorkingCopyMode::CowOverlay)
            .await
            .expect_err("cross-VM starting points must not be branchable");

        let message = err.to_string();
        assert!(
            message.contains("belongs to VM 'owner-vm', not 'attacker-vm'"),
            "unexpected error: {message}"
        );
    }

    #[tokio::test]
    async fn prepare_workspace_rejects_starting_point_without_vm_metadata() {
        let provider = build_provider();
        let mut sp =
            provider.create_clean_clone("https://example/repo.git", "abc123").await.unwrap();
        let StorageBackend::FsSnapshot { snapshot_meta, .. } = &mut sp.storage;
        snapshot_meta.remove("vm_id");

        let err = provider
            .prepare_workspace(&sp, WorkingCopyMode::CowOverlay)
            .await
            .expect_err("VM starting points must carry ownership metadata");

        let message = err.to_string();
        assert!(
            message.contains("is missing VM ownership metadata"),
            "unexpected error: {message}"
        );
    }

    const REPO: &str = "https://example/repo.git";

    fn snapshot_id_of(sp: &StartingPoint) -> String {
        let StorageBackend::FsSnapshot { snapshot_id, .. } = &sp.storage;
        snapshot_id.clone()
    }

    /// SEC-693: a caller's copy of a starting point is not evidence of what
    /// it may branch. Two sessions' starting points live in one VM. A caller
    /// that keeps its own starting point's id but swaps in the other
    /// session's snapshot id and metadata (which name this VM, so a check
    /// of the caller's metadata passes) must be refused, not handed a
    /// workspace branched from the other session's snapshot.
    #[tokio::test]
    async fn prepare_workspace_refuses_a_starting_point_naming_another_sessions_snapshot() {
        let session_a = build_provider();
        let provider = session_a.for_owner(session("session-b"));
        let theirs = session_a.create_clean_clone(REPO, "their-commit").await.unwrap();
        let mine = provider.create_clean_clone(REPO, "my-commit").await.unwrap();
        assert_ne!(snapshot_id_of(&theirs), snapshot_id_of(&mine));

        let mut forged = mine.clone();
        forged.storage = theirs.storage.clone();
        let err = provider
            .prepare_workspace(&forged, WorkingCopyMode::CowOverlay)
            .await
            .expect_err("a starting point naming another session's snapshot must be refused");
        let message = format!("{err:#}");
        assert!(
            message.contains(&snapshot_id_of(&theirs))
                && message.contains(&format!("recorded snapshot '{}'", snapshot_id_of(&mine))),
            "the refusal names the claimed and the recorded snapshot: {message}"
        );

        // The caller's own starting point, unaltered, still branches, and
        // from its own snapshot.
        let workspace = provider
            .prepare_workspace(&mine, WorkingCopyMode::CowOverlay)
            .await
            .expect("an unaltered starting point of this VM branches");
        assert_eq!(
            workspace.cleanup_token,
            format!("stub-branch-cleanup-{}", snapshot_id_of(&mine))
        );
    }

    /// SEC-693: only a starting point this provider holds can be branched. One
    /// it never recorded (another session's snapshot under an id this
    /// provider never issued) and one it has deleted are refused, although
    /// their metadata names this VM.
    #[tokio::test]
    async fn prepare_workspace_refuses_a_starting_point_the_vm_does_not_hold() {
        let provider = build_provider();
        let theirs = provider.create_clean_clone(REPO, "their-commit").await.unwrap();

        let mut unknown = theirs.clone();
        unknown.id = StartingPointId("vmsp-clean-test-vm-forged".to_string());
        let err = provider
            .prepare_workspace(&unknown, WorkingCopyMode::CowOverlay)
            .await
            .expect_err("a starting point this VM never recorded must be refused");
        let message = format!("{err:#}");
        assert!(
            message.contains("VM 'test-vm' holds no starting point vmsp-clean-test-vm-forged"),
            "unexpected error: {message}"
        );

        let deleted = provider.create_clean_clone(REPO, "deleted-commit").await.unwrap();
        provider.delete(&deleted.id).await.unwrap();
        let err = provider
            .prepare_workspace(&deleted, WorkingCopyMode::CowOverlay)
            .await
            .expect_err("a deleted starting point must not be branchable");
        let message = format!("{err:#}");
        assert!(
            message.contains(&format!("holds no starting point {}", deleted.id)),
            "unexpected error: {message}"
        );
    }

    /// SEC-693: one VM's provider serves every session the VM hosts, so each
    /// starting point is recorded with its owner and compared on every use.
    /// Session B presenting session A's starting point exactly as A holds it
    /// (its id, snapshot id and metadata, which name this VM and match the
    /// record) is refused as if the VM held no such starting point, and B
    /// can neither get, list, find, count nor delete it. A still can.
    #[tokio::test]
    async fn another_session_cannot_use_a_sessions_starting_point() {
        let session_a = build_provider();
        let session_b = session_a.for_owner(session("session-b"));
        let theirs = session_a.create_clean_clone(REPO, "their-commit").await.unwrap();

        let err = session_b
            .prepare_workspace(&theirs, WorkingCopyMode::CowOverlay)
            .await
            .expect_err("session B must not branch session A's starting point");
        let message = format!("{err:#}");
        assert!(
            message.contains(&format!(
                "VM 'test-vm' holds no starting point {} for 'session-b'",
                theirs.id
            )),
            "unexpected error: {message}"
        );
        assert!(
            session_b.get(&theirs.id).await.is_err(),
            "B must not get A's starting point"
        );
        assert!(
            session_b.list(REPO).await.unwrap().is_empty(),
            "B must list none of A's"
        );
        assert!(session_b.find(REPO, "their-commit", None).await.unwrap().is_none());
        assert_eq!(
            session_b.storage_stats().await.unwrap().starting_point_count,
            0
        );
        assert!(
            session_b.delete(&theirs.id).await.is_err(),
            "B must not delete A's starting point"
        );

        // B's attempts left A's starting point as it was: A still gets,
        // lists and branches it, from its own snapshot.
        assert_eq!(session_a.get(&theirs.id).await.unwrap().id, theirs.id);
        assert_eq!(session_a.list(REPO).await.unwrap().len(), 1);
        let workspace = session_a
            .prepare_workspace(&theirs, WorkingCopyMode::CowOverlay)
            .await
            .expect("session A branches its own starting point");
        assert_eq!(
            workspace.cleanup_token,
            format!("stub-branch-cleanup-{}", snapshot_id_of(&theirs))
        );
    }

    /// SEC-693: starting-point ids are random, not sequential. Two provider
    /// instances for one VM (two host processes) used to issue the same ids
    /// (`vmsp-clean-test-vm-1`, ...), and every id told the next. Each id now
    /// ends in 128 random bits (32 hex digits), and consecutive ids differ in
    /// most of those digits: a counter changes one or two of them, while two
    /// random suffixes agreeing in more than 24 of 32 digits has a chance
    /// below 1e-20.
    #[tokio::test]
    async fn starting_point_ids_are_random_not_sequential() {
        let first = build_provider();
        let second = build_provider();
        let mut ids = Vec::new();
        for provider in [&first, &first, &first, &second, &second] {
            ids.push(provider.create_clean_clone(REPO, "abc123").await.unwrap().id);
        }

        let suffixes: Vec<&str> = ids
            .iter()
            .map(|id| id.0.strip_prefix("vmsp-clean-test-vm-").expect("the id keeps its prefix"))
            .collect();
        for (id, suffix) in ids.iter().zip(&suffixes) {
            assert!(
                suffix.len() == 32 && suffix.chars().all(|c| c.is_ascii_hexdigit()),
                "{id} must end in 32 hex digits"
            );
        }
        for (i, a) in suffixes.iter().enumerate() {
            for b in &suffixes[i + 1..] {
                let differing = a.chars().zip(b.chars()).filter(|(x, y)| x != y).count();
                assert!(
                    differing >= 8,
                    "ids must not follow one another: {a} and {b} differ in {differing} digits"
                );
            }
        }
    }
}
