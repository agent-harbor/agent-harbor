// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AH5 against a real copy-on-write snapshot engine: sandbox jobs started
//! from a starting point held by the production [`ProviderStartingPointSource`]
//! over `HostFsStartingPointProvider` and the in-memory AgentHarborFS core
//! (`agentharborfs-core` `FsCore` with an in-memory backstore — real
//! snapshots, real branches, real copy-on-write).
//!
//! Test-double justification: the job substrate. An in-memory AgentHarborFS
//! branch has no host directory a process could `chdir` into (that needs the
//! FUSE mount and its daemon), so [`FsCoreJobBackend`] stands in for the
//! `local-sandbox` launcher: on "spawn" it performs the job's writes through
//! the `FsCore` file API inside the branch the manager handed it as the
//! working directory, and the job "exits" when terminated. Everything on the
//! starting-point side — resolution, branching, the branch's isolation from
//! the starting point, and dropping it on destroy, reconcile and cleanup-token
//! teardown — is the production code path on the real engine. Real job
//! processes inside a branch are covered by `starting_points.rs`.

use std::path::Path;

use agentharborfs_core::{BranchId, FsCore, OpenOptions, SnapshotId};
use ah_domain_types::fs_snapshots::{SnapshotProviderKind, WorkingCopyMode};
use ah_domain_types::starting_point::{StartingPoint, StorageBackend};
use ah_fs_snapshots_traits::{
    FsSnapshotProvider, PreparedWorkspace, ProviderCapabilities, SnapshotInfo, SnapshotPresence,
    SnapshotRef,
};
use ah_rest_api_contract::sandbox_jobs::{SandboxStartingPointKind, StartingPointRequest};
use ah_starting_point::{
    HostFsStartingPointProvider, InMemoryAgentHarborFsProvider, StartingPointProvider,
};

use super::*;

/// Lets the test keep a handle on the in-memory engine that the Layer-2
/// provider owns (it takes a `Box<dyn FsSnapshotProvider>`). Pure delegation.
struct Shared(Arc<InMemoryAgentHarborFsProvider>);

impl FsSnapshotProvider for Shared {
    fn kind(&self) -> SnapshotProviderKind {
        self.0.kind()
    }
    fn detect_capabilities(&self, repo: &Path) -> ProviderCapabilities {
        self.0.detect_capabilities(repo)
    }
    fn prepare_writable_workspace(
        &self,
        repo: &Path,
        mode: WorkingCopyMode,
    ) -> ah_fs_snapshots_traits::Result<PreparedWorkspace> {
        self.0.prepare_writable_workspace(repo, mode)
    }
    fn snapshot_now(
        &self,
        ws: &PreparedWorkspace,
        label: Option<&str>,
    ) -> ah_fs_snapshots_traits::Result<SnapshotRef> {
        self.0.snapshot_now(ws, label)
    }
    fn snapshot_presence(
        &self,
        snap: &SnapshotRef,
    ) -> ah_fs_snapshots_traits::Result<SnapshotPresence> {
        self.0.snapshot_presence(snap)
    }
    fn mount_readonly(&self, snap: &SnapshotRef) -> ah_fs_snapshots_traits::Result<PathBuf> {
        self.0.mount_readonly(snap)
    }
    fn branch_from_snapshot(
        &self,
        snap: &SnapshotRef,
        mode: WorkingCopyMode,
    ) -> ah_fs_snapshots_traits::Result<PreparedWorkspace> {
        self.0.branch_from_snapshot(snap, mode)
    }
    fn list_snapshots(&self, dir: &Path) -> ah_fs_snapshots_traits::Result<Vec<SnapshotInfo>> {
        self.0.list_snapshots(dir)
    }
    fn delete_snapshot(&self, snap: &SnapshotRef) -> ah_fs_snapshots_traits::Result<()> {
        self.0.delete_snapshot(snap)
    }
    fn cleanup(&self, token: &str) -> ah_fs_snapshots_traits::Result<()> {
        self.0.cleanup(token)
    }
}

/// The branch an in-memory AgentHarborFS workspace path names.
fn branch_of(workspace: &Path) -> BranchId {
    let name = workspace.file_name().unwrap().to_string_lossy();
    name.strip_prefix("ah-agentharborfs-inmem-")
        .unwrap_or_else(|| panic!("not an in-memory AgentHarborFS workspace: {name}"))
        .parse()
        .unwrap()
}

fn write_file(core: &FsCore, branch: BranchId, pid: u32, path: &str, data: &[u8]) {
    let pid = core.register_process(pid, 1, 0, 0);
    core.bind_process_to_branch_for_interpose_with_pid(branch, pid.as_u32())
        .unwrap();
    let path = Path::new(path);
    let opts = OpenOptions {
        read: true,
        write: true,
        create: true,
        truncate: true,
        ..Default::default()
    };
    let handle = match core.create_in_branch(branch, &pid, path, &opts) {
        Ok(h) => h,
        Err(_) => core.open_in_branch(branch, &pid, path, &opts).unwrap(),
    };
    core.write(&pid, handle, 0, data).unwrap();
    core.close(&pid, handle).unwrap();
}

fn read_file(core: &FsCore, branch: BranchId, path: &str) -> Option<String> {
    let pid = core.register_process(77_000, 1, 0, 0);
    let opts = OpenOptions {
        read: true,
        ..Default::default()
    };
    let handle = core.open_in_branch(branch, &pid, Path::new(path), &opts).ok()?;
    let mut buf = vec![0u8; 4096];
    let n = core.read(&pid, handle, 0, &mut buf).unwrap();
    core.close(&pid, handle).unwrap();
    Some(String::from_utf8_lossy(&buf[..n]).into_owned())
}

/// See the module header. The job "runs" by overwriting `/seed.txt` and
/// creating `/job-output.txt` in its working-directory branch; it stays
/// running until terminated.
struct FsCoreJobBackend {
    engine: Arc<InMemoryAgentHarborFsProvider>,
    next_pid: std::sync::atomic::AtomicU32,
}

struct FsCoreJob {
    exit: StdMutex<Option<tokio::sync::oneshot::Sender<JobExit>>>,
}

#[async_trait]
impl JobControl for FsCoreJob {
    async fn terminate(&self, _grace: Duration) {
        if let Some(tx) = self.exit.lock().unwrap().take() {
            let _ = tx.send(JobExit {
                exit_code: Some(143),
                detail: None,
                command: None,
            });
        }
    }
}

use std::sync::Mutex as StdMutex;

#[async_trait]
impl SubstrateBackend for FsCoreJobBackend {
    fn substrate(&self) -> SandboxSubstrate {
        SandboxSubstrate::LocalSandbox
    }
    fn isolation(&self) -> Vec<String> {
        vec!["test-fs-core".into()]
    }
    async fn spawn(&self, spec: SpawnSpec) -> Result<SpawnedJob> {
        let branch = branch_of(&spec.working_directory);
        let pid = 60_000 + self.next_pid.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        write_file(
            self.engine.core(),
            branch,
            pid,
            "/seed.txt",
            b"dirtied by the job",
        );
        write_file(self.engine.core(), branch, pid, "/job-output.txt", b"out");
        let (tx, rx) = tokio::sync::oneshot::channel();
        Ok(SpawnedJob {
            cleanup_payload: serde_json::json!({ "jobId": spec.job_id }),
            control: Arc::new(FsCoreJob {
                exit: StdMutex::new(Some(tx)),
            }),
            exit: rx,
        })
    }
    async fn cleanup_from_token(
        &self,
        _payload: &serde_json::Value,
        _grace: Duration,
    ) -> Result<SandboxCleanupOutcome> {
        Ok(SandboxCleanupOutcome::AlreadyFreed)
    }
}

struct Engine {
    fx: Fixture,
    engine: Arc<InMemoryAgentHarborFsProvider>,
    provider: Arc<HostFsStartingPointProvider>,
    starting_point: StartingPoint,
}

impl Engine {
    /// A starting point captured from a workspace holding `/seed.txt`.
    async fn new() -> Self {
        let engine = Arc::new(InMemoryAgentHarborFsProvider::new());
        write_file(
            engine.core(),
            BranchId::DEFAULT,
            1,
            "/seed.txt",
            b"pristine",
        );
        let provider = Arc::new(HostFsStartingPointProvider::new(Box::new(Shared(
            engine.clone(),
        ))));
        let starting_point = provider
            .capture_dirty(&PreparedWorkspace {
                exec_path: PathBuf::from("/workspace/repo"),
                working_copy: WorkingCopyMode::Worktree,
                provider: SnapshotProviderKind::AgentHarborFs,
                cleanup_token: "unused".into(),
            })
            .await
            .expect("capture a starting point");
        Self {
            fx: Fixture::new(),
            engine,
            provider,
            starting_point,
        }
    }

    fn source(&self) -> JobStartingPoints {
        JobStartingPoints::Supported(Arc::new(
            ProviderStartingPointSource::new(
                self.provider.clone(),
                SnapshotProviderKind::AgentHarborFs,
                TENANT,
            )
            .unwrap(),
        ))
    }

    async fn manager(&self) -> Arc<SandboxJobManager> {
        SandboxJobManager::open_with_starting_points(
            self.fx.config.clone(),
            vec![Arc::new(FsCoreJobBackend {
                engine: self.engine.clone(),
                next_pid: Default::default(),
            })],
            HashMap::new(),
            self.fx.signer.clone(),
            self.source(),
        )
        .await
        .expect("open manager")
    }

    fn id(&self) -> String {
        self.starting_point.id.as_str().to_string()
    }

    /// Content of `path` in a fresh branch of the starting point's snapshot.
    fn starting_point_file(&self, path: &str) -> Option<String> {
        let StorageBackend::FsSnapshot { snapshot_id, .. } = &self.starting_point.storage;
        let snapshot: SnapshotId = snapshot_id.parse().unwrap();
        let core = self.engine.core();
        let probe = core.branch_create_from_snapshot(snapshot, None).unwrap();
        let content = read_file(core, probe, path);
        core.branch_delete(probe, true).unwrap();
        content
    }

    fn job_branches(&self) -> Vec<BranchId> {
        // Every branch but the default one and the probes (deleted at once).
        self.engine
            .core()
            .branch_list()
            .into_iter()
            .map(|b| b.id)
            .filter(|id| *id != BranchId::DEFAULT)
            .collect()
    }
}

fn job_from(name: &str, sp: StartingPointRequest) -> CreateSandboxJobRequest {
    CreateSandboxJobRequest {
        starting_point: Some(sp),
        ..req(name, &["job"])
    }
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn job_writes_land_in_its_branch_never_in_the_starting_point() {
    let e = Engine::new().await;
    let m = e.manager().await;
    let job = m
        .create(
            TENANT,
            None,
            job_from("j1", StartingPointRequest::snapshot(e.id())),
        )
        .await
        .expect("create")
        .job;
    assert_eq!(job.state, SandboxJobState::Running, "{job:?}");
    let echo = job.starting_point.clone().unwrap();
    assert_eq!(echo.snapshot_id, e.id());
    assert_eq!(echo.kind, SandboxStartingPointKind::Dirty);
    assert_eq!(echo.repo, "/workspace/repo");
    assert_eq!(echo.source_commit, e.starting_point.base_commit);

    // The job's branch holds its writes …
    let branches = e.job_branches();
    assert_eq!(branches.len(), 1);
    let branch = branches[0];
    let core = e.engine.core();
    assert_eq!(
        read_file(core, branch, "/seed.txt").as_deref(),
        Some("dirtied by the job")
    );
    assert_eq!(
        read_file(core, branch, "/job-output.txt").as_deref(),
        Some("out")
    );
    // … and the starting point does not.
    assert_eq!(
        e.starting_point_file("/seed.txt").as_deref(),
        Some("pristine")
    );
    assert_eq!(e.starting_point_file("/job-output.txt"), None);
    assert!(m.starting_point_in_use(&e.id()));

    // A concurrent job gets its own branch of the same pristine state.
    let other = m
        .create(
            TENANT,
            None,
            job_from("j2", StartingPointRequest::snapshot(e.id())),
        )
        .await
        .unwrap()
        .job;
    assert_eq!(e.job_branches().len(), 2);

    // Destroy drops each job's branch and leaves the starting point.
    m.destroy(TENANT, &job.id, true).await.unwrap();
    assert!(!core.branch_exists(branch), "destroy drops the branch");
    assert!(m.starting_point_in_use(&e.id()), "j2 still holds it");
    m.destroy(TENANT, &other.id, true).await.unwrap();
    assert!(e.job_branches().is_empty());
    assert!(!m.starting_point_in_use(&e.id()));
    assert!(e.provider.get(&e.starting_point.id).await.is_ok());
    assert_eq!(
        e.starting_point_file("/seed.txt").as_deref(),
        Some("pristine")
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn restart_reconcile_and_cleanup_tokens_drop_real_branches() {
    let e = Engine::new().await;
    let m = e.manager().await;
    let kept = m
        .create(
            TENANT,
            None,
            job_from("kept", StartingPointRequest::snapshot(e.id())),
        )
        .await
        .unwrap()
        .job;
    assert_eq!(e.job_branches().len(), 1);
    // Crash: a fresh manager over the same ledger reconciles it away.
    std::mem::forget(m);
    let m = e.manager().await;
    assert_eq!(
        m.get(TENANT, &kept.id).unwrap().state,
        SandboxJobState::Destroyed
    );
    assert!(e.job_branches().is_empty(), "reconcile drops the branch");

    // A token redeemed where the ledger has no entry still drops it.
    let lost = m
        .create(
            TENANT,
            None,
            job_from("lost", StartingPointRequest::snapshot(e.id())),
        )
        .await
        .unwrap()
        .job;
    assert_eq!(e.job_branches().len(), 1);
    let mut cfg = e.fx.config.clone();
    cfg.ledger_dir = e.fx.config.ledger_dir.with_file_name("empty-ledger");
    let blank = SandboxJobManager::open_with_starting_points(
        cfg,
        vec![Arc::new(FsCoreJobBackend {
            engine: e.engine.clone(),
            next_pid: Default::default(),
        })],
        HashMap::new(),
        e.fx.signer.clone(),
        e.source(),
    )
    .await
    .unwrap();
    assert_eq!(
        blank.cleanup_token(TENANT, &lost.cleanup_token).await.unwrap(),
        SandboxCleanupOutcome::Freed
    );
    assert!(
        e.job_branches().is_empty(),
        "the token alone dropped the branch"
    );
    assert_eq!(
        e.starting_point_file("/seed.txt").as_deref(),
        Some("pristine")
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn real_provider_reports_unavailable_starting_points_without_recording_a_job() {
    let e = Engine::new().await;
    let m = e.manager().await;
    for sp in [
        StartingPointRequest::snapshot("no-such-starting-point"),
        // Held starting points are dirty captures; no clean build exists.
        StartingPointRequest::for_ref(
            "/workspace/repo",
            &e.starting_point.base_commit,
            SandboxStartingPointKind::CleanBuild,
        ),
        StartingPointRequest {
            max_age_seconds: Some(1),
            ..StartingPointRequest::snapshot(e.id())
        },
    ] {
        if sp.max_age_seconds.is_some() {
            tokio::time::sleep(Duration::from_millis(2100)).await;
        }
        let err = m.create(TENANT, None, job_from("cold", sp.clone())).await.unwrap_err();
        assert_eq!(err.code(), "starting-point-unavailable", "{sp:?}: {err:?}");
        assert!(err.detail().contains(&sp.key()), "{}", err.detail());
    }
    // Another tenant holds no starting points here.
    let err = m
        .create(
            "tenant-b",
            None,
            job_from("x", StartingPointRequest::snapshot(e.id())),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code(), "starting-point-unavailable");
    assert!(m.list(TENANT, &[], None, None, true).is_empty());
    assert!(e.job_branches().is_empty());
    // A provider that cannot branch is refused outright.
    assert!(
        ProviderStartingPointSource::new(e.provider.clone(), SnapshotProviderKind::Git, TENANT)
            .is_err()
    );
}
