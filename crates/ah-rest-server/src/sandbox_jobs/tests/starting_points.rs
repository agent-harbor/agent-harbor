// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AH5 lifecycle tests: sandbox jobs started from a starting point, with real
//! job processes.
//!
//! Test-double justification: these tests give the manager a
//! [`StartingPointSource`] whose starting points are plain directories and
//! whose "branch" is a fresh recursive copy of one, dropped by deleting it.
//! The providers that branch a snapshot into a real, process-visible
//! directory (ZFS, Btrfs, AgentHarborFS over FUSE) need root or a running
//! filesystem daemon, which a hermetic unit test cannot assume. What is under
//! test here is the manager's side of the contract with real processes, real
//! files and a real ledger: the job runs inside its own branch, its writes
//! never reach the starting point, the branch is an owned resource freed on
//! exit, destroy, TTL, startup reconcile and cleanup-token teardown, nothing
//! is recorded for an unresolvable starting point, and a starting point is in
//! use while a job holds a branch of it. Branching through a real
//! copy-on-write provider is covered by `starting_points_agentharborfs.rs`,
//! which drives the production `ProviderStartingPointSource` over the
//! in-memory AgentHarborFS core.

use std::path::{Path, PathBuf};
use std::sync::Mutex as StdMutex;
use std::sync::atomic::{AtomicU64, Ordering};

use ah_domain_types::fs_snapshots::{SnapshotProviderKind, WorkingCopyMode};
use ah_rest_api_contract::sandbox_jobs::{
    ResolvedStartingPoint, SandboxStartingPointKind, StartingPointCapability, StartingPointRequest,
    StartingPointSelector,
};

use super::*;

/// See the module header: starting points are directories, branches copies.
struct CopyDirSource {
    root: PathBuf,
    points: StdMutex<Vec<(ResolvedStartingPoint, PathBuf)>>,
    next: AtomicU64,
}

impl CopyDirSource {
    fn new(root: &Path) -> Arc<Self> {
        Arc::new(Self {
            root: root.to_path_buf(),
            points: StdMutex::new(Vec::new()),
            next: AtomicU64::new(0),
        })
    }

    /// Add a starting point whose content is `files`, made `age` ago.
    fn add(
        &self,
        id: &str,
        git_ref: Option<&str>,
        kind: SandboxStartingPointKind,
        age: chrono::Duration,
        files: &[(&str, &str)],
    ) -> PathBuf {
        let dir = self.root.join("points").join(id);
        std::fs::create_dir_all(&dir).unwrap();
        for (name, content) in files {
            std::fs::write(dir.join(name), content).unwrap();
        }
        self.points.lock().unwrap().push((
            ResolvedStartingPoint {
                snapshot_id: id.into(),
                repo: "https://example.com/org/repo".into(),
                git_ref: git_ref.map(Into::into),
                kind,
                source_commit: format!("commit-{id}"),
                created_at: chrono::Utc::now() - age,
            },
            dir.clone(),
        ));
        dir
    }

    fn branches(&self) -> Vec<PathBuf> {
        match std::fs::read_dir(self.root.join("branches")) {
            Ok(rd) => rd.flatten().map(|e| e.path()).collect(),
            Err(_) => Vec::new(),
        }
    }
}

fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let dest = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_tree(&entry.path(), &dest)?;
        } else {
            std::fs::copy(entry.path(), dest)?;
        }
    }
    Ok(())
}

#[async_trait]
impl StartingPointSource for CopyDirSource {
    fn capability(&self) -> StartingPointCapability {
        StartingPointCapability {
            supported: true,
            kinds: SandboxStartingPointKind::RESOLVABLE.to_vec(),
            reason: None,
        }
    }

    async fn resolve(
        &self,
        _tenant: &str,
        request: &StartingPointRequest,
    ) -> Result<ResolvedStartingPoint, ResolveError> {
        let points = self.points.lock().unwrap();
        let found = match request.selector().expect("validated") {
            StartingPointSelector::Snapshot { snapshot_id } => {
                points.iter().find(|(sp, _)| sp.snapshot_id == snapshot_id)
            }
            StartingPointSelector::Ref { git_ref, kind, .. } => points
                .iter()
                .filter(|(sp, _)| sp.kind == kind && sp.git_ref.as_deref() == Some(git_ref))
                .max_by_key(|(sp, _)| sp.created_at),
        };
        found
            .map(|(sp, _)| sp.clone())
            .ok_or_else(|| ResolveError::Unavailable("not held by the test source".into()))
    }

    async fn branch(&self, _tenant: &str, sp: &ResolvedStartingPoint) -> Result<JobBranch> {
        let src = {
            let points = self.points.lock().unwrap();
            points
                .iter()
                .find(|(p, _)| p.snapshot_id == sp.snapshot_id)
                .map(|(_, dir)| dir.clone())
                .context("starting point vanished")?
        };
        let n = self.next.fetch_add(1, Ordering::Relaxed);
        let dest = self.root.join("branches").join(format!("b{n}"));
        copy_tree(&src, &dest)?;
        Ok(JobBranch {
            exec_path: dest.clone(),
            working_copy: WorkingCopyMode::Isolated,
            provider: SnapshotProviderKind::Btrfs,
            cleanup_token: dest.to_string_lossy().into_owned(),
        })
    }

    async fn drop_branch(&self, branch: &JobBranch) -> Result<()> {
        remove_dir_all_if_exists(Path::new(&branch.cleanup_token))
    }
}

async fn manager_with(fx: &Fixture, sp: JobStartingPoints) -> Arc<SandboxJobManager> {
    let m = SandboxJobManager::open_with_starting_points(
        fx.config.clone(),
        vec![direct_backend()],
        HashMap::from([(SandboxSubstrate::Vm, "needs AH1".to_string())]),
        fx.signer.clone(),
        sp,
    )
    .await
    .expect("open manager");
    m.spawn_sweeper();
    m
}

fn from(name: &str, argv: &[&str], sp: StartingPointRequest) -> CreateSandboxJobRequest {
    CreateSandboxJobRequest {
        starting_point: Some(sp),
        ..req(name, argv)
    }
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn job_runs_in_a_private_branch_and_never_writes_the_starting_point() {
    let fx = Fixture::new();
    let points = tempfile::tempdir().unwrap();
    let source = CopyDirSource::new(points.path());
    let sp_dir = source.add(
        "sp-main",
        Some("refs/heads/main"),
        SandboxStartingPointKind::CleanBuild,
        chrono::Duration::minutes(5),
        &[("seed.txt", "pristine\n")],
    );
    let m = manager_with(&fx, JobStartingPoints::Supported(source.clone())).await;

    let script = "cat seed.txt; echo dirty > seed.txt; echo out > out.txt; pwd";
    let first = m
        .create(
            TENANT,
            None,
            from(
                "warm-1",
                &["sh", "-c", script],
                StartingPointRequest::snapshot("sp-main"),
            ),
        )
        .await
        .expect("create")
        .job;
    let echo = first.starting_point.clone().expect("echoed starting point");
    assert_eq!(echo.snapshot_id, "sp-main");
    assert_eq!(echo.kind, SandboxStartingPointKind::CleanBuild);
    assert_eq!(echo.source_commit, "commit-sp-main");
    assert_eq!(echo.git_ref.as_deref(), Some("refs/heads/main"));
    let first = wait_state(&m, &first.id, |j| j.state == SandboxJobState::Exited).await;
    assert_eq!(first.exit_code, Some(0));
    let out = read_log(&m, &first.id, "stdout");
    let mut lines = out.lines();
    assert_eq!(
        lines.next(),
        Some("pristine"),
        "the job sees the starting point's state"
    );
    let branch_dir = PathBuf::from(lines.next().expect("pwd"));
    assert!(
        branch_dir.starts_with(points.path().join("branches")),
        "{branch_dir:?}"
    );
    // The starting point is untouched; the branch is gone (R2).
    assert_eq!(
        std::fs::read_to_string(sp_dir.join("seed.txt")).unwrap(),
        "pristine\n"
    );
    assert!(!sp_dir.join("out.txt").exists());
    assert!(!branch_dir.exists(), "branch freed on completion");
    assert!(!m.starting_point_in_use("sp-main"));

    // The next job starts from the same, pristine state, resolved by ref.
    let second = m
        .create(
            TENANT,
            None,
            from(
                "warm-2",
                &["sh", "-c", "cat seed.txt; ls"],
                StartingPointRequest::for_ref(
                    "https://example.com/org/repo",
                    "refs/heads/main",
                    SandboxStartingPointKind::CleanBuild,
                ),
            ),
        )
        .await
        .unwrap()
        .job;
    let second = wait_state(&m, &second.id, |j| j.state == SandboxJobState::Exited).await;
    assert_eq!(read_log(&m, &second.id, "stdout"), "pristine\nseed.txt\n");
    assert!(
        source.branches().is_empty(),
        "no residue: {:?}",
        source.branches()
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn destroy_ttl_and_restart_reconcile_drop_the_branch_and_keep_the_starting_point() {
    let fx = Fixture::new();
    let points = tempfile::tempdir().unwrap();
    let source = CopyDirSource::new(points.path());
    let sp_dir = source.add(
        "sp-1",
        None,
        SandboxStartingPointKind::CleanClone,
        chrono::Duration::zero(),
        &[("seed.txt", "pristine\n")],
    );
    let m = manager_with(&fx, JobStartingPoints::Supported(source.clone())).await;
    let sp = || StartingPointRequest::snapshot("sp-1");

    // DELETE.
    let job = m.create(TENANT, None, from("d", &["sleep", "300"], sp())).await.unwrap().job;
    let job = wait_state(&m, &job.id, |j| j.state == SandboxJobState::Running).await;
    assert_eq!(source.branches().len(), 1);
    assert!(
        m.starting_point_in_use("sp-1"),
        "a live job holds its starting point"
    );
    assert!(
        starting_points_in_use(&fx.config.ledger_dir).unwrap().contains("sp-1"),
        "and so does its durable ledger record (read by other processes)"
    );
    m.destroy(TENANT, &job.id, true).await.unwrap();
    assert!(source.branches().is_empty(), "destroy drops the branch");
    assert!(!m.starting_point_in_use("sp-1"));
    assert!(starting_points_in_use(&fx.config.ledger_dir).unwrap().is_empty());

    // TTL.
    let mut ttl = from("t", &["sleep", "300"], sp());
    ttl.ttl_seconds = Some(1);
    let ttl = m.create(TENANT, None, ttl).await.unwrap().job;
    let ttl = wait_state(&m, &ttl.id, |j| j.state == SandboxJobState::Destroyed).await;
    assert_eq!(
        ttl.termination_reason,
        Some(SandboxTerminationReason::TtlExpired)
    );
    assert!(
        source.branches().is_empty(),
        "the TTL sweeper drops the branch"
    );

    // Crash + restart: the reconcile FREEs the job, branch included.
    let job = m.create(TENANT, None, from("r", &["sleep", "300"], sp())).await.unwrap().job;
    let pid = pid_of(&job);
    assert_eq!(source.branches().len(), 1);
    std::mem::forget(m);
    let second = manager_with(&fx, JobStartingPoints::Supported(source.clone())).await;
    let job = second.get(TENANT, &job.id).unwrap();
    assert_eq!(job.state, SandboxJobState::Destroyed);
    assert_eq!(
        job.termination_reason,
        Some(SandboxTerminationReason::ServerRestart)
    );
    assert!(source.branches().is_empty(), "reconcile drops the branch");
    assert!(!second.starting_point_in_use("sp-1"));
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while alive(pid) && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!alive(pid));

    assert_eq!(
        std::fs::read_to_string(sp_dir.join("seed.txt")).unwrap(),
        "pristine\n"
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn cleanup_token_alone_drops_the_branch() {
    let fx = Fixture::new();
    let points = tempfile::tempdir().unwrap();
    let source = CopyDirSource::new(points.path());
    source.add(
        "sp-1",
        None,
        SandboxStartingPointKind::Dirty,
        chrono::Duration::zero(),
        &[],
    );
    let m = manager_with(&fx, JobStartingPoints::Supported(source.clone())).await;
    let job = m
        .create(
            TENANT,
            None,
            from(
                "lost",
                &["sleep", "300"],
                StartingPointRequest::snapshot("sp-1"),
            ),
        )
        .await
        .unwrap()
        .job;
    assert_eq!(source.branches().len(), 1);
    // Same identity, empty ledger: only the token knows the branch.
    let mut other_cfg = fx.config.clone();
    other_cfg.ledger_dir = fx.config.ledger_dir.with_file_name("other-ledger");
    let other = SandboxJobManager::open_with_starting_points(
        other_cfg,
        vec![direct_backend()],
        HashMap::new(),
        fx.signer.clone(),
        JobStartingPoints::Supported(source.clone()),
    )
    .await
    .unwrap();
    assert_eq!(
        other.cleanup_token(TENANT, &job.cleanup_token).await.unwrap(),
        SandboxCleanupOutcome::Freed
    );
    assert!(!alive(pid_of(&job)));
    assert!(source.branches().is_empty(), "the token carried the branch");
    m.destroy(TENANT, &job.id, true).await.unwrap();
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn unresolvable_starting_points_are_rejected_without_a_ledger_entry() {
    let fx = Fixture::new();
    let points = tempfile::tempdir().unwrap();
    let source = CopyDirSource::new(points.path());
    source.add(
        "sp-old",
        Some("refs/heads/main"),
        SandboxStartingPointKind::CleanBuild,
        chrono::Duration::hours(2),
        &[],
    );
    let m = manager_with(&fx, JobStartingPoints::Supported(source.clone())).await;
    let stale = StartingPointRequest {
        max_age_seconds: Some(3600),
        ..StartingPointRequest::for_ref(
            "https://example.com/org/repo",
            "refs/heads/main",
            SandboxStartingPointKind::CleanBuild,
        )
    };
    for (sp, key_part) in [
        (
            StartingPointRequest::snapshot("sp-unknown"),
            "snapshotId=sp-unknown",
        ),
        (
            StartingPointRequest::for_ref(
                "https://example.com/org/repo",
                "refs/heads/dev",
                SandboxStartingPointKind::CleanBuild,
            ),
            "ref=refs/heads/dev",
        ),
        (stale, "maxAgeSeconds=3600"),
    ] {
        let err = m.create(TENANT, None, from("cold", &["true"], sp)).await.unwrap_err();
        assert_eq!(err.status(), 422, "{err:?}");
        assert_eq!(err.code(), "starting-point-unavailable");
        assert!(err.detail().contains(key_part), "{}", err.detail());
    }
    // The same starting point within its age bound resolves.
    let fresh = StartingPointRequest {
        max_age_seconds: Some(3 * 3600),
        ..StartingPointRequest::snapshot("sp-old")
    };
    let ok = m.create(TENANT, None, from("ok", &["true"], fresh)).await.unwrap().job;
    wait_state(&m, &ok.id, |j| j.state == SandboxJobState::Exited).await;
    // Only the successful launch was ever recorded; nothing was branched for
    // the rejected ones.
    let records = m.list(TENANT, &[], None, None, true);
    assert_eq!(records.len(), 1, "{records:?}");
    let on_disk = std::fs::read_dir(&fx.config.ledger_dir)
        .unwrap()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .count();
    assert_eq!(on_disk, 1);
    assert!(source.branches().is_empty());

    // workingDirectory and startingPoint are mutually exclusive.
    let mut both = from("both", &["true"], StartingPointRequest::snapshot("sp-old"));
    both.working_directory = Some(points.path().to_string_lossy().into_owned());
    let err = m.create(TENANT, None, both).await.unwrap_err();
    assert_eq!((err.status(), err.code()), (422, "invalid-sandbox-option"));
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn without_a_branching_provider_starting_points_are_refused_and_not_advertised() {
    let fx = Fixture::new();
    let m = manager_with(
        &fx,
        JobStartingPoints::Unsupported("no snapshot provider that can branch".into()),
    )
    .await;
    let err = m
        .create(
            TENANT,
            None,
            from("x", &["true"], StartingPointRequest::snapshot("s")),
        )
        .await
        .unwrap_err();
    assert_eq!((err.status(), err.code()), (422, "invalid-sandbox-option"));
    assert!(err.detail().contains("no snapshot provider that can branch"));
    let manifest = m.capabilities().unwrap().manifest;
    assert!(!manifest.starting_points.supported);
    assert!(manifest.starting_points.kinds.is_empty());
    // The plain constructor is the same: unsupported.
    let plain = fx.manager().await;
    assert!(!plain.capabilities().unwrap().manifest.starting_points.supported);
    assert!(std::fs::read_dir(&fx.config.ledger_dir).unwrap().next().is_none());

    // With a source the manifest advertises the resolvable kinds…
    let points = tempfile::tempdir().unwrap();
    let mut fx2 = Fixture::new();
    fx2.config.max_concurrent_jobs = 4;
    let with = manager_with(
        &fx2,
        JobStartingPoints::Supported(CopyDirSource::new(points.path())),
    )
    .await;
    let signed = with.capabilities().unwrap();
    let manifest =
        verify_signed_manifest(&signed, &fx2.signer.verifying_key(), chrono::Utc::now()).unwrap();
    assert!(manifest.starting_points.supported);
    assert_eq!(
        manifest.starting_points.kinds,
        vec![
            SandboxStartingPointKind::CleanBuild,
            SandboxStartingPointKind::CleanClone
        ]
    );
    // …and substrates other than local-sandbox still refuse the field: an
    // unavailable one before anything else (501), as for any launch.
    let mut vm = from("vm", &["true"], StartingPointRequest::snapshot("s"));
    vm.substrate = SandboxSubstrate::Vm;
    assert_eq!(
        with.create(TENANT, None, vm).await.unwrap_err().status(),
        501
    );
    // An available non-local substrate rejects it as an option (422) before
    // anything is recorded.
    let fx3 = Fixture::new();
    let cloud = SandboxJobManager::open_with_starting_points(
        fx3.config.clone(),
        vec![
            direct_backend(),
            Arc::new(
                ProcessSubstrateBackend::new(
                    SandboxSubstrate::CloudVm,
                    vec![],
                    Arc::new(|spec: &SpawnSpec| Ok(spec.command.iter().map(Into::into).collect())),
                )
                .unwrap(),
            ),
        ],
        HashMap::new(),
        fx3.signer.clone(),
        JobStartingPoints::Supported(CopyDirSource::new(points.path())),
    )
    .await
    .unwrap();
    let mut on_cloud = from("c", &["true"], StartingPointRequest::snapshot("s"));
    on_cloud.substrate = SandboxSubstrate::CloudVm;
    let err = cloud.create(TENANT, None, on_cloud).await.unwrap_err();
    assert_eq!((err.status(), err.code()), (422, "invalid-sandbox-option"));
    assert!(err.detail().contains("cloud-vm"), "{}", err.detail());
    assert!(std::fs::read_dir(&fx3.config.ledger_dir).unwrap().next().is_none());
}
