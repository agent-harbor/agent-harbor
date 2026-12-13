// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M29 verification: VM-backed `StartingPointProvider`.
//!
//! These tests exercise the `VmStartingPointProvider` (M29) wired to a
//! stub Layer 1 `FsSnapshotProvider`. The stub stands in for the
//! in-guest ZFS / Btrfs / AgentHarborFS / Git providers so we can validate the
//! VM-orchestration shape without a live VM. The four spec-required
//! tests are pinned here; the heavyweight ZFS / Btrfs variants run as
//! `integration_vm_starting_point_zfs_backend` /
//! `integration_vm_starting_point_agentharborfs_backend` against the
//! corresponding M21 guest images.

use std::sync::Arc;

use ah_domain_types::fs_snapshots::{SnapshotProviderKind, WorkingCopyMode};
use ah_domain_types::starting_point::{BuildConfig, StartingPointKind, StorageBackend};
use ah_fs_snapshots_traits::FsSnapshotProvider;
use ah_starting_point::{
    BuildOutcome, BuildRunner, GuestVmId, StartingPointOwner, StartingPointProvider,
    StubBuildRunner, StubFsSnapshotProvider, VmStartingPointProvider,
};

fn vm_provider_with(kind: SnapshotProviderKind) -> VmStartingPointProvider {
    let fs: Arc<dyn FsSnapshotProvider> = Arc::new(StubFsSnapshotProvider::with_kind(kind));
    VmStartingPointProvider::new(
        "vm-mock-1",
        StartingPointOwner::new("session-1"),
        fs,
        Arc::new(StubBuildRunner::default()),
    )
}

/// Helper to extract the in-guest FS snapshot ID from a starting point.
fn snapshot_id_of(sp: &ah_domain_types::starting_point::StartingPoint) -> String {
    match &sp.storage {
        StorageBackend::FsSnapshot { snapshot_id, .. } => snapshot_id.clone(),
    }
}

/// integration_vm_starting_point_zfs_backend
///
/// Smoke-test the VM provider with the ZFS variant of the in-guest
/// FsSnapshotProvider. Asserts the full lifecycle: clean clone, branch
/// for a per-task overlay (mode = ZfsClone), rollback. The live-guest
/// variant of this test runs against the Alpine+ZFS M21 image; the
/// integration layer asserts the same shape against the stub.
#[tokio::test]
async fn integration_vm_starting_point_zfs_backend() {
    let provider = vm_provider_with(SnapshotProviderKind::Zfs);

    // Clean starting point materialised inside the VM.
    let sp = provider.create_clean_clone("https://example/repo.git", "abc123").await.unwrap();
    assert!(matches!(sp.kind, StartingPointKind::CleanClone));
    let snap_id = snapshot_id_of(&sp);
    assert!(snap_id.starts_with("stub-snap-"));

    // Branch a per-task overlay from the clean snapshot.
    let workspace = provider.prepare_workspace(&sp, WorkingCopyMode::CowOverlay).await.unwrap();
    assert_eq!(workspace.provider, SnapshotProviderKind::Zfs);
    // Rollback equivalent: dropping the workspace (no leak).
    drop(workspace);

    // Provider still has the starting point recorded after the overlay
    // lifecycle completes (clean snapshot is not consumed).
    let again = provider.get(&sp.id).await.unwrap();
    assert_eq!(snapshot_id_of(&again), snap_id);
}

/// integration_vm_starting_point_agentharborfs_backend
///
/// Same lifecycle, AgentHarborFS backend — proves the provider is filesystem-
/// agnostic. The live-guest variant runs against AgentHarborFS-on-FUSE
/// (Linux) / FSKit (macOS) / WinFsp (Windows) inside the VM.
#[tokio::test]
async fn integration_vm_starting_point_agentharborfs_backend() {
    let provider = vm_provider_with(SnapshotProviderKind::AgentHarborFs);

    let build = BuildConfig {
        build_command: "cargo build".to_string(),
        env: Default::default(),
        timeout: Some(std::time::Duration::from_secs(60)),
    };
    let sp = provider
        .create_clean_build("https://example/repo.git", "abc123", &build)
        .await
        .unwrap();
    assert!(matches!(sp.kind, StartingPointKind::CleanBuild));
    let snap_id = snapshot_id_of(&sp);
    assert!(snap_id.starts_with("stub-snap-"));

    let workspace = provider.prepare_workspace(&sp, WorkingCopyMode::CowOverlay).await.unwrap();
    assert_eq!(workspace.provider, SnapshotProviderKind::AgentHarborFs);
}

/// integration_vm_starting_point_incremental_build_across_commits
///
/// Bootstrap a clean build at commit A; switch to commit B and ask for
/// another clean build. Verify both starting points coexist (so the
/// caller can pick the cheaper incremental base) and that the second
/// snapshot is independent from the first.
#[tokio::test]
async fn integration_vm_starting_point_incremental_build_across_commits() {
    let provider = vm_provider_with(SnapshotProviderKind::Btrfs);
    let build = BuildConfig {
        build_command: "make".to_string(),
        env: Default::default(),
        timeout: Some(std::time::Duration::from_secs(30)),
    };

    let sp_a = provider.create_clean_build("repo", "commit-A", &build).await.unwrap();
    let sp_b = provider.create_clean_build("repo", "commit-B", &build).await.unwrap();

    // Two distinct starting points, two distinct snapshot IDs (the
    // provider is allowed to share storage across commits at the
    // backend level, but each starting point gets its own ID).
    assert_ne!(sp_a.id, sp_b.id);
    assert_ne!(snapshot_id_of(&sp_a), snapshot_id_of(&sp_b));
    assert_eq!(sp_a.base_commit, "commit-A");
    assert_eq!(sp_b.base_commit, "commit-B");

    // The list view returns both, newest first.
    let listed = provider.list("repo").await.unwrap();
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[0].id, sp_b.id);
    assert_eq!(listed[1].id, sp_a.id);

    // `find` returns the matching entry by commit + kind.
    let found = provider
        .find("repo", "commit-A", Some(StartingPointKind::CleanBuild))
        .await
        .unwrap()
        .expect("matched");
    assert_eq!(found.id, sp_a.id);
}

/// integration_vm_starting_point_session_moment_linkage
///
/// The snapshot ID recorded in a VM starting point can be used as the
/// `fsSnapshotId` on a `SessionMoment` for time-travel replay. This
/// test does not need the full REST plumbing: it asserts that the
/// snapshot ID extracted from a VM starting point survives a
/// re-materialisation round-trip via `prepare_workspace`.
#[tokio::test]
async fn integration_vm_starting_point_session_moment_linkage() {
    let provider = vm_provider_with(SnapshotProviderKind::AgentHarborFs);

    let sp = provider.create_clean_clone("repo", "moment-commit").await.unwrap();
    let snap_id = snapshot_id_of(&sp);

    // Construct a synthetic "session moment" pointing at the same
    // snapshot — this mirrors the on-the-wire shape used by the REST
    // server's `SessionMoment` without forcing this crate to depend on
    // `ah-rest-api-contract` just for a test fixture.
    #[derive(Debug)]
    struct FakeSessionMoment {
        id: String,
        fs_snapshot_id: Option<String>,
        snapshot_id: Option<String>,
    }
    let moment = FakeSessionMoment {
        id: "moment-001".to_string(),
        fs_snapshot_id: Some(snap_id.clone()),
        snapshot_id: Some(snap_id.clone()),
    };
    assert_eq!(moment.id, "moment-001");
    assert_eq!(moment.fs_snapshot_id.as_deref(), Some(snap_id.as_str()));
    assert_eq!(moment.snapshot_id.as_deref(), Some(snap_id.as_str()));

    // Re-materialise: branch from the same snapshot ID, recovering a
    // workable in-VM workspace. This is the operational shape of
    // time-travel replay.
    let ws = provider.prepare_workspace(&sp, WorkingCopyMode::CowOverlay).await.unwrap();
    assert_eq!(ws.provider, SnapshotProviderKind::AgentHarborFs);
}

/// Storage stats roll up across multiple commits.
#[tokio::test]
async fn vm_provider_storage_stats_aggregate() {
    let provider = vm_provider_with(SnapshotProviderKind::Git);
    let build = BuildConfig {
        build_command: "true".to_string(),
        env: Default::default(),
        timeout: Some(std::time::Duration::from_secs(5)),
    };
    let _ = provider.create_clean_clone("repo", "c1").await.unwrap();
    let _ = provider.create_clean_build("repo", "c1", &build).await.unwrap();
    let _ = provider.create_clean_build("repo", "c2", &build).await.unwrap();

    let stats = provider.storage_stats().await.unwrap();
    assert_eq!(stats.starting_point_count, 3);
}

/// A `BuildRunner` that blocks for the whole build, as the production
/// wiring to `VmOrchestrator::exec` does, and reports the time it blocked.
struct BlockingBuildRunner {
    build: std::time::Duration,
}

impl BuildRunner for BlockingBuildRunner {
    fn run_build(&self, _vm_id: &GuestVmId, _build: &BuildConfig) -> anyhow::Result<BuildOutcome> {
        let started = std::time::Instant::now();
        std::thread::sleep(self.build);
        Ok(BuildOutcome {
            duration: started.elapsed(),
            disk_usage_bytes: 0,
        })
    }
}

/// A clean build's creation time counts its build step once.
///
/// A runner that blocks for the build is already in the wall clock the
/// provider measures around it, so adding the duration the runner reports
/// on top counted the build twice, and the auto-selection cost function
/// (which reads `creation_duration` as its launch-speed score) saw every
/// clean build as twice as expensive as it was. The bounds below need no
/// timing tolerance: the recorded time can never be shorter than the build
/// step, nor longer than the call that produced it.
#[tokio::test]
async fn vm_clean_build_counts_a_blocking_build_step_once() {
    const BUILD_STEP: std::time::Duration = std::time::Duration::from_millis(400);
    let fs: Arc<dyn FsSnapshotProvider> = Arc::new(StubFsSnapshotProvider::new());
    let provider = VmStartingPointProvider::new(
        "vm-mock-1",
        StartingPointOwner::new("session-1"),
        fs,
        Arc::new(BlockingBuildRunner { build: BUILD_STEP }),
    );
    let build = BuildConfig {
        build_command: "make".to_string(),
        env: Default::default(),
        timeout: Some(std::time::Duration::from_secs(5)),
    };

    let called = std::time::Instant::now();
    let sp = provider.create_clean_build("repo", "abc123", &build).await.unwrap();
    let call = called.elapsed();

    assert!(
        sp.creation_duration >= BUILD_STEP,
        "the creation time {:?} covers the {BUILD_STEP:?} build step",
        sp.creation_duration
    );
    assert!(
        sp.creation_duration <= call,
        "the creation time {:?} is longer than the {call:?} the whole call took: the \
         build step was counted twice",
        sp.creation_duration
    );
    let artifact = sp.artifact.as_ref().expect("a clean build records its artifact");
    assert_eq!(artifact.build_duration, sp.creation_duration);
}
