// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tracked-branch maintenance (`ah_starting_point::branch_maintenance`).
//!
//! `specs/Session-Starting-Points.md` § "Tracked Branch Maintenance" makes a
//! maintenance loop fetch each tracked ref, resolve its latest commit and
//! build the Layer-4 artifact that is missing, while one updater owns a
//! `(project, execution-environment, ref)` at a time. The unit tests in
//! `src/branch_maintenance.rs` drive the service only through `refresh` and
//! only with mock resolvers, so the Git-backed resolver, the worker's
//! scheduled pass, the status listing and the in-flight report were never
//! checked. These tests pin them through the public API.
//!
//! The Git tests use throwaway repositories in temporary directories. They
//! reach the resolver's `git ls-remote` route through a `file://` URL, so they
//! need `git` but no network.

use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_config_types::starting_point::{TrackedExecutionEnvironmentConfig, TrackedRefConfig};
use ah_domain_types::starting_point::{
    StartingPointArchitecture, StartingPointArtifactKind, StartingPointExecutionEnvironment,
    StartingPointExecutionEnvironmentKind,
};
use ah_process_output::ReliableOutput;
use ah_starting_point::branch_maintenance::{
    BranchMaintenanceError, BranchMaintenanceKey, BranchMaintenanceOutcome,
    BranchMaintenancePolicy, BranchMaintenanceService, BranchMaintenanceWorker, BranchRefResolver,
    EmptyLayer4ArtifactCatalog, GitBranchRefResolver, Layer4ArtifactBuilder, Layer4ArtifactSummary,
    Layer4BuildRequest, RefreshTrigger,
};
use async_trait::async_trait;
use chrono::Utc;
use tempfile::TempDir;
use tokio::sync::oneshot;

/// The commit every mock resolution answers with.
const TIP_COMMIT: &str = "1111111111111111111111111111111111111111";

/// The repository the mock-resolved tracked refs name.
const REPO_URL: &str = "https://example.test/repo.git";

/// The tracked ref, in the full form the config documentation uses.
const MAIN_REF: &str = "refs/heads/main";

// ---------------------------------------------------------------------------
// Test doubles and fixtures
// ---------------------------------------------------------------------------

/// Resolves every ref to [`TIP_COMMIT`]: a remote whose tip does not move.
struct FixedTipResolver;

#[async_trait]
impl BranchRefResolver for FixedTipResolver {
    async fn fetch_and_resolve(
        &self,
        _repo_url: &str,
        _ref_name: &str,
    ) -> Result<String, BranchMaintenanceError> {
        Ok(TIP_COMMIT.to_string())
    }
}

/// The artifact the test builders report for `request`.
fn artifact_for(request: &Layer4BuildRequest) -> Layer4ArtifactSummary {
    Layer4ArtifactSummary {
        artifact_identity: format!("artifact-{}", request.resolved_source_commit),
        resolved_source_commit: request.resolved_source_commit.clone(),
        source_ref: Some(request.key.ref_name.clone()),
        created_at: Utc::now(),
    }
}

/// Builds every request at once and records it, so a test can see which keys
/// a pass built, for which commit and on which trigger.
#[derive(Default)]
struct RecordingBuilder {
    requests: Mutex<Vec<Layer4BuildRequest>>,
}

impl RecordingBuilder {
    fn requests(&self) -> Vec<Layer4BuildRequest> {
        self.requests.lock().expect("requests lock").clone()
    }
}

#[async_trait]
impl Layer4ArtifactBuilder for RecordingBuilder {
    async fn build_layer4_artifact(
        &self,
        request: Layer4BuildRequest,
    ) -> Result<Layer4ArtifactSummary, BranchMaintenanceError> {
        let artifact = artifact_for(&request);
        self.requests.lock().expect("requests lock").push(request);
        Ok(artifact)
    }
}

/// Parks inside the build until the test releases it, so the test can look
/// at the service while a refresh owns the key. It tells the test through
/// `started` that the build has begun.
struct GatedBuilder {
    started: Mutex<Option<oneshot::Sender<()>>>,
    release: Mutex<Option<oneshot::Receiver<()>>>,
}

#[async_trait]
impl Layer4ArtifactBuilder for GatedBuilder {
    async fn build_layer4_artifact(
        &self,
        request: Layer4BuildRequest,
    ) -> Result<Layer4ArtifactSummary, BranchMaintenanceError> {
        // Each end is taken in a statement of its own, so no lock guard lives
        // across the `.await` below.
        let started = self.started.lock().expect("started lock").take();
        let release = self.release.lock().expect("release lock").take();
        if let Some(started) = started {
            started.send(()).expect("the test waits for the build to start");
        }
        if let Some(release) = release {
            release.await.expect("the test releases the build");
        }
        Ok(artifact_for(&request))
    }
}

/// A service over [`FixedTipResolver`], the empty catalog (so that every
/// refresh has to build) and `builder`.
fn service_with(builder: Arc<dyn Layer4ArtifactBuilder>) -> BranchMaintenanceService {
    BranchMaintenanceService::new(
        Arc::new(FixedTipResolver),
        Arc::new(EmptyLayer4ArtifactCatalog),
        builder,
    )
}

/// A `local-vm` execution environment named `name` that wants a
/// `local-vm-image` for Linux on `arch`.
fn vm_environment(name: &str, arch: &str) -> TrackedExecutionEnvironmentConfig {
    TrackedExecutionEnvironmentConfig {
        kind: "local-vm".to_string(),
        name: name.to_string(),
        os: "linux".to_string(),
        arch: arch.to_string(),
        variant: None,
        artifact_kind: "local-vm-image".to_string(),
    }
}

/// `project`'s tracked [`MAIN_REF`] of [`REPO_URL`], kept warm for
/// `environments`, with the default cadence and staleness.
fn tracked_ref(
    project: &str,
    environments: Vec<TrackedExecutionEnvironmentConfig>,
) -> TrackedRefConfig {
    TrackedRefConfig {
        project: project.to_string(),
        repo_url: REPO_URL.to_string(),
        ref_name: MAIN_REF.to_string(),
        execution_environments: environments,
        ..TrackedRefConfig::default()
    }
}

/// The key that [`tracked_ref`] with one [`vm_environment`] describes,
/// written out field by field rather than derived from the config, so a test
/// that compares against it also checks the derivation.
fn vm_key(project: &str, name: &str, arch: &str) -> BranchMaintenanceKey {
    BranchMaintenanceKey {
        project: project.to_string(),
        repo_url: REPO_URL.to_string(),
        ref_name: MAIN_REF.to_string(),
        environment: StartingPointExecutionEnvironment {
            kind: StartingPointExecutionEnvironmentKind::LocalVm,
            name: name.to_string(),
        },
        architecture: StartingPointArchitecture {
            os: "linux".to_string(),
            arch: arch.to_string(),
            variant: None,
        },
        artifact_kind: StartingPointArtifactKind::LocalVmImage,
    }
}

/// A throwaway Git repository whose [`MAIN_REF`] the tests move.
struct GitRepo {
    dir: TempDir,
}

impl GitRepo {
    fn new() -> Self {
        let repo = Self {
            dir: TempDir::new().expect("create a temporary directory for the repository"),
        };
        repo.git(&["init", "--quiet"]);
        // Name the branch explicitly: the host's `init.defaultBranch` may
        // name another one.
        repo.git(&["symbolic-ref", "HEAD", MAIN_REF]);
        repo.git(&["config", "user.email", "branch-maintenance@example.invalid"]);
        repo.git(&["config", "user.name", "Branch Maintenance Test"]);
        // A signing key configured globally could need a TTY.
        repo.git(&["config", "commit.gpgSign", "false"]);
        repo
    }

    /// The repository's path, as a tracked ref names a local repository.
    fn path(&self) -> &str {
        self.dir.path().to_str().expect("the temporary directory path is UTF-8")
    }

    /// A `file://` URL of the repository. It is not an existing path, so
    /// `GitBranchRefResolver` resolves it as a remote, with `git ls-remote`.
    fn file_url(&self) -> String {
        // `file:///tmp/...` on Unix, `file:///C:/...` on Windows.
        let path = self.path().replace('\\', "/");
        format!("file:///{}", path.trim_start_matches('/'))
    }

    /// Commit on the checked-out branch and return the new commit id.
    fn commit(&self, message: &str) -> String {
        self.git(&["commit", "--quiet", "--allow-empty", "-m", message]);
        self.git(&["rev-parse", "HEAD"])
    }

    /// Run `git` in the repository, fail the test if it fails, and return
    /// its trimmed standard output.
    fn git(&self, args: &[&str]) -> String {
        let mut command = Command::new("git");
        command.arg("-C").arg(self.dir.path()).args(args);
        // Inside a Git hook these name the hook's repository, which would
        // then receive the fixture's `init`, `config` and `commit`.
        for variable in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
            command.env_remove(variable);
        }
        let output = command.reliable_output().expect("run git");
        assert!(
            output.status.success(),
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }
}

// ---------------------------------------------------------------------------
// GitBranchRefResolver
// ---------------------------------------------------------------------------

/// A tracked ref of a local repository resolves to the commit the ref points
/// at now, and follows the ref when it moves. (`GitBranchRefResolver`:
/// "Local filesystem repositories fall back to `git -C <repo> rev-parse
/// <ref>`"; the spec's step 2, "Resolving the latest commit for each tracked
/// ref".)
///
/// Kills: `src/branch_maintenance.rs:291:9: replace <impl BranchRefResolver for GitBranchRefResolver>::fetch_and_resolve -> Result<String, BranchMaintenanceError> with Ok(String::new())`
/// Kills: `src/branch_maintenance.rs:291:9: replace <impl BranchRefResolver for GitBranchRefResolver>::fetch_and_resolve -> Result<String, BranchMaintenanceError> with Ok("xyzzy".into())`
#[tokio::test]
async fn git_resolver_resolves_a_local_repository_ref_to_its_current_commit() {
    let repo = GitRepo::new();
    let first = repo.commit("first");

    let resolved = GitBranchRefResolver
        .fetch_and_resolve(repo.path(), MAIN_REF)
        .await
        .expect("an existing ref of a local repository resolves");
    assert_eq!(resolved, first);

    // A new commit moves the ref: the next resolution must return it, not a
    // value remembered from the first.
    let second = repo.commit("second");
    let resolved = GitBranchRefResolver
        .fetch_and_resolve(repo.path(), MAIN_REF)
        .await
        .expect("the moved ref resolves");
    assert_eq!(resolved, second);
}

/// A tracked ref of a remote repository resolves, with `git ls-remote <repo>
/// <ref>`, to the commit the remote's ref points at (`GitBranchRefResolver`:
/// "Remote repositories are resolved with `git ls-remote <repo> <ref>`").
///
/// Kills: `src/branch_maintenance.rs:877:5: replace resolve_remote_git_ref -> Result<String, BranchMaintenanceError> with Ok(String::new())`
/// Kills: `src/branch_maintenance.rs:952:26: delete ! in parse_ls_remote_commit`
/// Kills: `src/branch_maintenance.rs:291:9: replace <impl BranchRefResolver for GitBranchRefResolver>::fetch_and_resolve -> Result<String, BranchMaintenanceError> with Ok(String::new())`
/// Kills: `src/branch_maintenance.rs:291:9: replace <impl BranchRefResolver for GitBranchRefResolver>::fetch_and_resolve -> Result<String, BranchMaintenanceError> with Ok("xyzzy".into())`
#[tokio::test]
async fn git_resolver_resolves_a_remote_ref_with_ls_remote() {
    let repo = GitRepo::new();
    let tip = repo.commit("first");
    let url = repo.file_url();
    // Were the URL an existing path, the resolver would take its local route
    // and this test would not exercise `git ls-remote` at all.
    assert!(
        !Path::new(&url).exists(),
        "{url} must not name an existing path"
    );

    let resolved = GitBranchRefResolver
        .fetch_and_resolve(&url, MAIN_REF)
        .await
        .expect("an existing ref of a remote repository resolves");
    assert_eq!(resolved, tip);
}

/// A ref that does not exist is a `Resolve` error that names the repository
/// and the ref, on the local and on the remote route, never an invented
/// commit: the service turns that error into the actionable failure "Check
/// that the remote is reachable and that <ref> exists in <repo>"
/// (`BranchRefResolver`: "resolves them to immutable commits").
///
/// Kills: `src/branch_maintenance.rs:291:9: replace <impl BranchRefResolver for GitBranchRefResolver>::fetch_and_resolve -> Result<String, BranchMaintenanceError> with Ok(String::new())`
/// Kills: `src/branch_maintenance.rs:291:9: replace <impl BranchRefResolver for GitBranchRefResolver>::fetch_and_resolve -> Result<String, BranchMaintenanceError> with Ok("xyzzy".into())`
/// Kills: `src/branch_maintenance.rs:877:5: replace resolve_remote_git_ref -> Result<String, BranchMaintenanceError> with Ok(String::new())`
#[tokio::test]
async fn git_resolver_reports_a_missing_ref_as_a_resolve_error() {
    let repo = GitRepo::new();
    repo.commit("first");
    let missing = "refs/heads/does-not-exist";

    for repo_url in [repo.path().to_string(), repo.file_url()] {
        let error = GitBranchRefResolver
            .fetch_and_resolve(&repo_url, missing)
            .await
            .expect_err("a ref that does not exist must not resolve");
        match error {
            BranchMaintenanceError::Resolve {
                repo_url: failed_repo,
                ref_name,
                ..
            } => {
                assert_eq!(failed_repo, repo_url);
                assert_eq!(ref_name, missing);
            }
            other => panic!("expected a Resolve error for {repo_url}, got {other:?}"),
        }
    }
}

// ---------------------------------------------------------------------------
// BranchMaintenanceWorker
// ---------------------------------------------------------------------------

/// A worker exposes the tracked refs it was configured with, which are the
/// refs its scheduled passes cover ("Run one scheduled pass across all
/// configured tracked refs").
///
/// Kills: `src/branch_maintenance.rs:371:9: replace BranchMaintenanceWorker::tracked_refs -> &[TrackedRefConfig] with Vec::leak(Vec::new())`
#[test]
fn worker_exposes_its_configured_tracked_refs() {
    let configured = vec![
        tracked_ref("project-a", vec![vm_environment("qemu-linux", "x86_64")]),
        tracked_ref("project-b", vec![vm_environment("qemu-linux", "aarch64")]),
    ];
    let worker = BranchMaintenanceWorker::new(
        service_with(Arc::new(RecordingBuilder::default())),
        configured.clone(),
    );

    assert_eq!(worker.tracked_refs(), configured.as_slice());
}

/// One scheduled pass refreshes every `(tracked ref, execution environment)`
/// key of the configuration with the `Scheduled` trigger: it resolves the ref
/// and builds the artifact that the empty catalog lacks
/// (`BranchMaintenanceWorker::run_scheduled_pass`: "Run one scheduled pass
/// across all configured tracked refs"; the spec's steps 1 to 4). The order
/// of the refreshes is not promised, so the test does not check it.
///
/// Kills: `src/branch_maintenance.rs:376:9: replace BranchMaintenanceWorker::run_scheduled_pass -> Vec<BranchMaintenanceRefresh> with vec![]`
/// Kills: `src/branch_maintenance.rs:61:9: replace BranchMaintenanceKey::from_tracked_ref -> Result<Vec<Self>, BranchMaintenanceError> with Ok(vec![])`
#[tokio::test]
async fn scheduled_pass_refreshes_every_environment_of_every_tracked_ref() {
    let builder = Arc::new(RecordingBuilder::default());
    let worker = BranchMaintenanceWorker::new(
        service_with(builder.clone() as Arc<dyn Layer4ArtifactBuilder>),
        vec![
            tracked_ref(
                "project-a",
                vec![
                    vm_environment("qemu-linux", "x86_64"),
                    vm_environment("qemu-linux-arm", "aarch64"),
                ],
            ),
            tracked_ref("project-b", vec![vm_environment("qemu-linux", "x86_64")]),
        ],
    );
    let expected = [
        vm_key("project-a", "qemu-linux", "x86_64"),
        vm_key("project-a", "qemu-linux-arm", "aarch64"),
        vm_key("project-b", "qemu-linux", "x86_64"),
    ];

    let refreshes = worker.run_scheduled_pass().await;

    assert_eq!(
        refreshes.len(),
        expected.len(),
        "one refresh per configured key: {refreshes:?}"
    );
    for key in &expected {
        let refresh = refreshes
            .iter()
            .find(|refresh| refresh.key == *key)
            .expect("every configured key is refreshed");
        assert_eq!(refresh.resolved_source_commit.as_deref(), Some(TIP_COMMIT));
        let result = refresh.status.last_result.as_ref().expect("a refreshed key has a result");
        assert_eq!(result.trigger, RefreshTrigger::Scheduled);
        assert_eq!(result.outcome, BranchMaintenanceOutcome::Built);
    }

    // The pass built each key once, at the resolved tip, as a scheduled
    // refresh.
    let requests = builder.requests();
    assert_eq!(
        requests.len(),
        expected.len(),
        "one build per key: {requests:?}"
    );
    for key in &expected {
        assert!(
            requests.iter().any(|request| request.key == *key
                && request.resolved_source_commit == TIP_COMMIT
                && request.trigger == RefreshTrigger::Scheduled),
            "no scheduled build of {key} at {TIP_COMMIT}: {requests:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// BranchMaintenanceService status reporting
// ---------------------------------------------------------------------------

/// The status listing holds one entry per maintenance key that has been
/// refreshed, each equal to that key's current status. The REST server serves
/// it as `GET /api/v1/starting-points/branch-maintenance/status`, whose
/// `statuses` "holds one entry per maintained `(project, ref, environment)`
/// that has been refreshed" (`specs/REST-Service/API.md`). Its order is not
/// promised, so the test does not check it.
///
/// Kills: `src/branch_maintenance.rs:616:9: replace BranchMaintenanceService::all_statuses -> Vec<BranchMaintenanceStatus> with vec![]`
#[tokio::test]
async fn all_statuses_lists_each_refreshed_key_once() {
    let service = service_with(Arc::new(RecordingBuilder::default()));
    let first = vm_key("project-a", "qemu-linux", "x86_64");
    let second = vm_key("project-b", "qemu-linux", "aarch64");
    let never_refreshed = vm_key("project-c", "qemu-linux", "x86_64");

    // Refreshing a key twice still makes one maintained key.
    for key in [&first, &first, &second] {
        service
            .refresh(
                key.clone(),
                BranchMaintenancePolicy::default(),
                RefreshTrigger::Manual,
            )
            .await;
    }
    // Reading a key's status does not make it a maintained key.
    assert!(service.status(&never_refreshed).await.last_result.is_none());

    let statuses = service.all_statuses().await;

    assert_eq!(
        statuses.len(),
        2,
        "one entry per refreshed key: {statuses:?}"
    );
    for key in [&first, &second] {
        let listed = statuses
            .iter()
            .find(|status| status.key == *key)
            .expect("every refreshed key is listed");
        assert_eq!(*listed, service.status(key).await);
    }
}

/// While a refresh owns a key, the key's status reports that refresh as in
/// flight, with its trigger, and completing the refresh clears it
/// (`BranchMaintenanceInFlight`: "Details for the refresh currently owning a
/// key"; the status endpoint reports "in-flight and last-result status").
///
/// Kills: `src/branch_maintenance.rs:697:9: replace BranchMaintenanceService::mark_in_flight with ()`
#[tokio::test]
async fn status_reports_the_refresh_that_owns_a_key_as_in_flight() {
    let (started_tx, mut started_rx) = oneshot::channel();
    let (release_tx, release_rx) = oneshot::channel();
    let service = service_with(Arc::new(GatedBuilder {
        started: Mutex::new(Some(started_tx)),
        release: Mutex::new(Some(release_rx)),
    }));
    let key = vm_key("project-a", "qemu-linux", "x86_64");

    let refresh = service.refresh(
        key.clone(),
        BranchMaintenancePolicy::default(),
        RefreshTrigger::Webhook,
    );
    tokio::pin!(refresh);
    // Drive the refresh until it parks in the builder. A refresh that ends
    // without reaching the builder fails the test instead of hanging it.
    tokio::select! {
        biased;
        started = &mut started_rx => started.expect("the builder reports its start"),
        finished = &mut refresh => {
            panic!("the refresh ended before it reached the builder: {finished:?}")
        }
    }

    let during = service.status(&key).await;
    let in_flight = during
        .in_flight
        .as_ref()
        .expect("the refresh that owns the key is reported in flight");
    assert_eq!(in_flight.trigger, RefreshTrigger::Webhook);
    assert!(
        during.last_result.is_none(),
        "nothing has completed for the key yet"
    );

    release_tx.send(()).expect("the builder waits for its release");
    let finished = refresh.await;
    assert_eq!(
        finished
            .status
            .last_result
            .as_ref()
            .expect("a completed refresh has a result")
            .outcome,
        BranchMaintenanceOutcome::Built
    );
    assert!(
        service.status(&key).await.in_flight.is_none(),
        "a completed refresh is no longer in flight"
    );
}

// ---------------------------------------------------------------------------
// BranchMaintenancePolicy
// ---------------------------------------------------------------------------

/// A tracked ref's `refresh-cadence` and `stale-after` are a number with a
/// unit, one of `s`, `m`, `h` or `d` (the parser's own error: "expected s, m,
/// h, or d"; the starting-point config writes durations such as `30d`). Any
/// other unit is an invalid config.
///
/// Kills: `src/branch_maintenance.rs:852:9: delete match arm "d" in parse_duration`
/// Kills: `src/branch_maintenance.rs:833:5: replace parse_duration_opt -> Result<Option<Duration>, BranchMaintenanceError> with Ok(Some(Default::default()))`
#[test]
fn tracked_ref_durations_take_seconds_minutes_hours_and_days() {
    let cases = [
        ("45s", Duration::from_secs(45)),
        ("5m", Duration::from_secs(5 * 60)),
        ("2h", Duration::from_secs(2 * 60 * 60)),
        ("1d", Duration::from_secs(24 * 60 * 60)),
    ];
    for (text, expected) in cases {
        let mut config = tracked_ref("project-a", vec![vm_environment("qemu-linux", "x86_64")]);
        config.refresh_cadence = Some(text.to_string());
        config.stale_after = Some(text.to_string());

        let policy = BranchMaintenancePolicy::from_tracked_ref(&config)
            .unwrap_or_else(|error| panic!("{text:?} is a valid duration: {error}"));

        assert_eq!(policy.refresh_cadence, expected, "refresh-cadence {text:?}");
        assert_eq!(policy.stale_after, expected, "stale-after {text:?}");
    }

    let mut config = tracked_ref("project-a", vec![vm_environment("qemu-linux", "x86_64")]);
    config.stale_after = Some("1w".to_string());
    assert!(
        matches!(
            BranchMaintenancePolicy::from_tracked_ref(&config),
            Err(BranchMaintenanceError::InvalidConfig(_))
        ),
        "a unit other than s, m, h or d is an invalid config"
    );
}
