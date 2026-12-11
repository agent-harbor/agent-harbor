// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `VmStartingPointProvider` (M29) and the Layer 1 `StubFsSnapshotProvider`
//! it is exercised against.
//!
//! Every fixture is synthetic: the stub provider never touches a real
//! filesystem and the stub build runner reports a duration without sleeping,
//! so the tests are deterministic, need no VM and make no timing assumption.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use crate::support::ContractLog;
use ah_domain_types::fs_snapshots::{SnapshotProviderKind, WorkingCopyMode};
use ah_domain_types::starting_point::BuildConfig;
use ah_fs_snapshots_traits::{
    Error as SnapshotError, FsSnapshotProvider, PreparedWorkspace, SnapshotRef,
};
use ah_starting_point::{
    StartingPointProvider, StubBuildRunner, StubFsSnapshotProvider, VmStartingPointProvider,
};

/// Repository URL shared by the fixtures; it is recorded, never resolved.
const REPO: &str = "https://example/vm-contracts.git";

/// Identifier of the synthetic VM that hosts the in-guest provider.
const VM_ID: &str = "vm-contract-1";

/// A VM provider over the given in-guest stub, with the zero-duration stub
/// build runner.
fn vm_provider_over(fs: StubFsSnapshotProvider) -> VmStartingPointProvider {
    VmStartingPointProvider::with_stub_build_runner(VM_ID, Arc::new(fs))
}

/// The per-task half of the documented VM lifecycle: materialise a clean
/// clone inside the VM, then branch a writable overlay from it.
async fn per_task_overlay(provider: &VmStartingPointProvider) -> PreparedWorkspace {
    let starting_point = provider
        .create_clean_clone(REPO, "commit-per-task")
        .await
        .expect("clean clone inside the VM");
    provider
        .prepare_workspace(&starting_point, WorkingCopyMode::CowOverlay)
        .await
        .expect("overlay branched from the clean clone")
}

/// A clean build's recorded creation time covers the in-guest build step
/// that the build runner reports.
///
/// Documented behaviour: a `BuildRunner` returns its `BuildOutcome` "so the
/// provider can record stats on the produced `StartingPoint`", and
/// `BuildOutcome::duration` is the "Duration of the build step". A clean
/// build runs that step before its snapshot is taken, so the starting
/// point's `creation_duration` ("time taken to create this starting point")
/// and the artifact's build duration can never be shorter than the step.
/// The auto-selection cost function reads `creation_duration` as its
/// launch-speed score (docs/starting-points.md), so dropping or subtracting
/// the build step would make an expensive build look free.
///
/// `StubBuildRunner` reports one synthetic hour without sleeping, so the
/// bound holds deterministically. Only the lower bound is pinned: it stays
/// valid if the provider stops counting a blocking build twice.
///
/// Kills: `src/vm_provider.rs:277:51: replace + with - in VmStartingPointProvider::materialise`
#[tokio::test]
async fn vm_clean_build_creation_duration_covers_reported_build_step() {
    let mut log = ContractLog::new("vm-clean-build-creation-duration");
    let build_step = Duration::from_secs(3_600);
    let provider = VmStartingPointProvider::new(
        VM_ID,
        Arc::new(StubFsSnapshotProvider::new()),
        Arc::new(StubBuildRunner {
            duration: build_step,
        }),
    );
    let build = BuildConfig {
        build_command: "make".to_string(),
        ..BuildConfig::default()
    };

    let starting_point = provider
        .create_clean_build(REPO, "commit-with-build", &build)
        .await
        .expect("clean build inside the VM");
    let artifact = starting_point
        .artifact
        .as_ref()
        .expect("new starting points always carry artifact metadata");
    log.record(format!(
        "build_step={build_step:?}\ncreation_duration={:?}\nartifact_build_duration={:?}",
        starting_point.creation_duration, artifact.build_duration
    ));

    assert!(
        starting_point.creation_duration >= build_step,
        "creation_duration {:?} must include the {build_step:?} build step",
        starting_point.creation_duration
    );
    assert!(
        artifact.build_duration >= build_step,
        "artifact build_duration {:?} must include the {build_step:?} build step",
        artifact.build_duration
    );
}

/// `cleanup_workspace` reclaims a per-task overlay through the in-guest
/// provider's `cleanup` and reports the guest's failure instead of success.
///
/// Documented behaviour: `StartingPointProvider::cleanup_workspace` must be
/// called on every completion and error path because "the provider owns the
/// cleanup-token format", and the VM provider's per-task lifecycle branches
/// an overlay inside the VM and rolls it back on completion (vm_provider.rs
/// module docs). A provider that answers `Ok(())` without asking the guest
/// leaks every overlay and hides the leak from its caller. The control half
/// shows the same lifecycle succeeding against a healthy guest, so the error
/// can only come from the in-guest cleanup the stub was told to fail.
///
/// Kills: `src/vm_provider.rs:468:9: replace <impl StartingPointProvider for VmStartingPointProvider>::cleanup_workspace -> Result<()> with Ok(())`
/// Kills: `src/stub_provider.rs:196:9: replace <impl FsSnapshotProvider for StubFsSnapshotProvider>::cleanup -> ah_fs_snapshots_traits::Result<()> with Ok(())`
/// Kills: `src/stub_provider.rs:95:9: replace StubFsSnapshotProvider::cleanup_result -> ah_fs_snapshots_traits::Result<()> with Ok(())`
#[tokio::test]
async fn vm_cleanup_workspace_reports_in_guest_cleanup_failure() {
    const INJECTED: &str = "injected in-guest cleanup failure";
    let mut log = ContractLog::new("vm-cleanup-workspace-in-guest-failure");

    // Control: a healthy guest completes clean clone, overlay and cleanup.
    let healthy = vm_provider_over(StubFsSnapshotProvider::new());
    let healthy_workspace = per_task_overlay(&healthy).await;
    healthy
        .cleanup_workspace(&healthy_workspace)
        .await
        .expect("cleanup of a healthy in-guest overlay succeeds");

    // The same lifecycle against a guest whose cleanup fails deterministically.
    let failing = vm_provider_over(StubFsSnapshotProvider::with_cleanup_error(INJECTED));
    let workspace = per_task_overlay(&failing).await;
    log.record(format!("cleanup_token={}", workspace.cleanup_token));
    let error = failing
        .cleanup_workspace(&workspace)
        .await
        .expect_err("a failed in-guest cleanup must not be reported as success");
    let rendered = format!("{error:#}");
    log.record(format!("cleanup_error={rendered}"));
    assert!(
        rendered.contains(INJECTED),
        "the in-guest cleanup error must reach the caller, got: {rendered}"
    );
}

/// `StubFsSnapshotProvider::with_cleanup_error` fails both Layer 1 teardown
/// verbs with the configured cleanup error, while the default stub's
/// teardown succeeds.
///
/// Documented behaviour: `with_cleanup_error` configures "deterministic
/// cleanup failure for lifecycle regression tests", and the default stub is
/// a "no-op" backend whose `cleanup()` "succeeds silently". Lifecycle tests
/// reach the failure through both verbs: workspace teardown calls `cleanup`,
/// and retained-snapshot reclamation reaches `delete_snapshot` through the
/// trait's default `delete_retained_snapshot` (host_fs's persistent delete
/// test). The control half matters for `delete_snapshot`: the trait's
/// default implementation always errors, so without the stub's own override
/// the failure assertions would pass for the wrong reason.
///
/// Kills: `src/stub_provider.rs:196:9: replace <impl FsSnapshotProvider for StubFsSnapshotProvider>::cleanup -> ah_fs_snapshots_traits::Result<()> with Ok(())`
/// Kills: `src/stub_provider.rs:192:9: replace <impl FsSnapshotProvider for StubFsSnapshotProvider>::delete_snapshot -> ah_fs_snapshots_traits::Result<()> with Ok(())`
/// Kills: `src/stub_provider.rs:95:9: replace StubFsSnapshotProvider::cleanup_result -> ah_fs_snapshots_traits::Result<()> with Ok(())`
#[test]
fn stub_cleanup_error_fails_workspace_cleanup_and_snapshot_delete() {
    const INJECTED: &str = "injected stub cleanup failure";
    const TOKEN: &str = "stub-branch-cleanup-stub-snap-contract";
    let mut log = ContractLog::new("stub-cleanup-error-teardown-verbs");
    let snapshot = SnapshotRef {
        id: "stub-snap-contract".to_string(),
        label: None,
        provider: SnapshotProviderKind::Git,
        meta: HashMap::new(),
    };

    // Control: the default stub is a no-op backend, so both verbs succeed.
    let healthy = StubFsSnapshotProvider::new();
    healthy.cleanup(TOKEN).expect("default stub cleanup succeeds silently");
    healthy
        .delete_snapshot(&snapshot)
        .expect("default stub snapshot delete succeeds");

    let failing = StubFsSnapshotProvider::with_cleanup_error(INJECTED);
    let cleanup = failing.cleanup(TOKEN).expect_err("configured failure must fail cleanup");
    let delete = failing
        .delete_snapshot(&snapshot)
        .expect_err("configured failure must fail delete_snapshot");
    log.record(format!(
        "cleanup_error={cleanup:?}\ndelete_error={delete:?}"
    ));
    for (verb, error) in [("cleanup", &cleanup), ("delete_snapshot", &delete)] {
        assert!(
            matches!(error, SnapshotError::SnapshotCleanupFailed { .. }),
            "{verb} must fail as a cleanup failure, got {error:?}"
        );
        assert!(
            error.to_string().contains(INJECTED),
            "{verb} must carry the configured message, got: {error}"
        );
    }
}
