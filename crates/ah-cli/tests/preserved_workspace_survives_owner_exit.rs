// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cells for the one thing that made `--keep-workspaces` and
//! [`review_teardown_decision`] ineffective on ZFS: **a preservation decision
//! has to outlive the process that made it.**
//!
//! A session-owned ZFS workspace is kept alive by a detached owner-liveness
//! worker (`ah agent workspace heartbeat`) bound to an exact owner pid. While
//! the owner lives the worker renews the resource intent; the moment the owner
//! pid disappears it runs the workspace's cleanup obligation. That worker used
//! to consult nothing at all before destroying the clone — not
//! `--keep-workspaces`, not the run's teardown refusal — so a workspace a run
//! had deliberately kept was destroyed seconds after `ah review` returned. In a
//! real session a reviewer's security fix survived only because it was extracted
//! by hand from the doomed clone.
//!
//! ## Why this is driven with a synthetic owner
//!
//! The behaviour under test belongs to a *detached* process reacting to the
//! death of *another* process, so there is nothing to call and assert on: the
//! only honest way to exercise it is to be the one who owns both pids. These
//! tests therefore spawn a `sleep` as the synthetic owner, hand its pid and
//! start-time to the real `ah agent workspace heartbeat` worker, wait until the
//! worker has proven it is bound (the ledger's owner heartbeat advances), then
//! kill the owner and read what happened to the durable resource intent.
//!
//! ## What is real here and what is not
//!
//! Real: the `ah` binary, the detached worker, the owner-death detection, the
//! resource-intent ledger, the promotion, and the teardown the worker drives.
//! Not real: the ZFS substrate. The seeded intents name datasets in a pool that
//! does not exist, and no privileged snapshot daemon is running, so the
//! `zfs destroy` the release direction issues fails at the daemon boundary.
//! That is enough, because the question these tests ask is *whether teardown was
//! entered at all*, and the ledger answers it: `run_zfs_cleanup_state_machine`
//! marks the intent `terminating` **before** it touches the substrate, so
//! `terminating` is the durable footprint of "this worker decided to destroy the
//! workspace" and `running` is the footprint of "it decided not to".
//!
//! What that leaves uncovered: that `zfs destroy` itself is not issued for a
//! preserved closure. It cannot be reached on a host without the privileged
//! daemon, and the decision it hangs off is the one asserted here.

#![cfg(unix)]

use ah_process_output::ReliableOutput;
use ah_process_output::ReliableWaitWithOutput;
#[path = "common/env_snapshot.rs"]
mod env_snapshot;

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime};

use ah_cli::review::{
    ReviewRunLifetime, ReviewWorkspaceCleanupTarget, ReviewerSessions, cleanup_review_run_resources,
};
use ah_fs_snapshots::reconciler::{
    ZfsOwnerLeaseDecision, decide_zfs_intent_lease, zfs_intent_is_persistent,
};
use ah_fs_snapshots::resource_provider::zfs_identity::{plan_clone_name, plan_snapshot_name};
use ah_local_db::{
    Database, ResourceIntent, ResourceIntentPlan, ResourceIntentState, ResourceIntentStore,
    ResourceProvider,
};
use tempfile::TempDir;

// ---------------------------------------------------------------------------
// Fixture
// ---------------------------------------------------------------------------

/// One ledger for the whole test binary.
///
/// Deliberately shared: every test needs `AH_HOME` to point at the same place
/// its children write, and tests in one binary run in parallel, so handing each
/// test its own `AH_HOME` would have them overwrite each other's process
/// environment. One value set repeatedly is idempotent, and the tests are kept
/// independent by giving each its own branch id instead.
fn ah_home() -> &'static Path {
    static HOME: OnceLock<TempDir> = OnceLock::new();
    HOME.get_or_init(|| TempDir::new().expect("create test AH_HOME")).path()
}

fn point_at_test_ledger() -> &'static Path {
    let home = ah_home();
    std::env::set_var("AH_HOME", home);
    std::env::set_var("HOME", home);
    home
}

async fn open_ledger() -> Database {
    Database::open_daemon_default()
        .await
        .expect("open the test resource-intent ledger")
}

fn ah_bin() -> PathBuf {
    PathBuf::from(option_env!("CARGO_BIN_EXE_ah").unwrap_or("target/debug/ah"))
}

fn ah_command() -> Command {
    let mut command = Command::new(ah_bin());
    command.env("AH_HOME", ah_home()).env("HOME", ah_home());
    command
}

/// Seed the durable state `ah branch create` leaves behind for a session-owned
/// ZFS workspace: the ownership root, an R1 intent naming the exact planned
/// closure, and the R2 identity write-back that advances it to `running`.
///
/// The pool name is one that cannot exist, so nothing here can touch a real
/// dataset even if a privileged daemon were listening.
async fn seed_session_owned_zfs_workspace(
    store: &ResourceIntentStore,
    branch: &str,
) -> (ResourceIntent, String) {
    let dataset = format!("ah-no-such-pool/{branch}");
    let clone = plan_clone_name(&dataset, branch);
    store.ensure_branch(branch).await.expect("commit the ownership root");
    let intent = store
        .commit_intent(&ResourceIntentPlan {
            branch_id: branch.to_string(),
            provider: ResourceProvider::Zfs,
            resource_kind: "workspace-closure".to_string(),
            planned_name: clone.clone(),
            idempotency_token: format!("zfs-workspace:{branch}"),
        })
        .await
        .expect("commit the write-ahead intent");
    let intent = store
        .record_identity(&intent.id, &clone)
        .await
        .expect("record the substrate identity");
    let token = ah_fs_snapshots::zfs_workspace_cleanup_token_from_intent(&intent)
        .expect("derive the transport cleanup token from the durable intent");
    // The token names the closure children-before-parents, which is what makes
    // it deletion authority; assert the fixture really is a closure token and
    // not a bare clone, so these tests exercise the harder shape.
    assert_eq!(
        ah_fs_snapshots::zfs_cleanup_targets(&token).expect("parse the cleanup token"),
        vec![clone.clone(), plan_snapshot_name(&dataset, branch)],
        "the seeded token must name the clone and then its origin snapshot"
    );
    (intent, token)
}

fn unique_branch(prefix: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    format!("{prefix}-{}-{nanos}", std::process::id())
}

// ---------------------------------------------------------------------------
// Driving a real detached worker against a synthetic owner
// ---------------------------------------------------------------------------

struct SyntheticOwner {
    process: Child,
    start_time: u64,
}

impl SyntheticOwner {
    fn spawn() -> Self {
        let process = Command::new("sleep")
            .arg("600")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn the synthetic workspace owner");
        let start_time = process_start_time(process.id())
            .expect("the synthetic owner must be visible to the process table");
        Self {
            process,
            start_time,
        }
    }

    fn pid(&self) -> u32 {
        self.process.id()
    }

    fn kill(&mut self) {
        self.process.kill().expect("kill the synthetic owner");
        self.process.wait().expect("reap the synthetic owner");
    }
}

fn process_start_time(pid: u32) -> Option<u64> {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

    let pid = Pid::from_u32(pid);
    let mut system = System::new();
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[pid]),
        true,
        ProcessRefreshKind::everything(),
    );
    system.process(pid).map(|process| process.start_time())
}

fn spawn_heartbeat_worker(
    branch: &str,
    owner: &SyntheticOwner,
    cleanup_token: &str,
    exec_path: &Path,
) -> Child {
    ah_command()
        .args([
            "agent",
            "workspace",
            "heartbeat",
            "--branch-id",
            branch,
            "--owner-pid",
            &owner.pid().to_string(),
            "--owner-start-time",
            &owner.start_time.to_string(),
            "--interval-secs",
            "1",
            "--cleanup-token",
            cleanup_token,
            "--exec-path",
        ])
        .arg(exec_path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn the owner-liveness worker")
}

/// Block until the worker has renewed the branch's owner heartbeat at least
/// once. This is what proves the worker is running, bound to our owner, and
/// reading our ledger — without it, a test that killed the owner immediately
/// could pass because the worker had not started yet.
async fn await_worker_bound(store: &ResourceIntentStore, branch: &str, baseline: &str) {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let seen = store
            .branch_last_seen(branch)
            .await
            .expect("read the branch heartbeat")
            .expect("the seeded branch must exist");
        if seen != baseline {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "the owner-liveness worker never renewed branch {branch}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Wait for the worker to exit after its owner died, and report what it said.
fn await_worker_exit(mut worker: Child) -> (bool, String) {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        match worker.try_wait().expect("poll the owner-liveness worker") {
            Some(status) => {
                let output = worker.reliable_wait_with_output().expect("collect worker output");
                return (
                    status.success(),
                    format!(
                        "{}{}",
                        String::from_utf8_lossy(&output.stdout),
                        String::from_utf8_lossy(&output.stderr)
                    ),
                );
            }
            None => {
                assert!(
                    Instant::now() < deadline,
                    "the owner-liveness worker outlived its owner by more than a minute"
                );
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
}

async fn reread(store: &ResourceIntentStore, intent: &ResourceIntent) -> ResourceIntent {
    store
        .get(&intent.id)
        .await
        .expect("re-read the resource intent")
        .expect("the resource intent must still exist")
}

// ---------------------------------------------------------------------------
// The properties
// ---------------------------------------------------------------------------

/// **The defect, inverted.** A workspace whose intent was preserved is still
/// there after its owner dies, and the worker that noticed the death says so and
/// exits cleanly instead of tearing it down.
#[tokio::test]
#[serial_test::serial(env)]
async fn a_preserved_workspace_survives_its_owners_death() {
    let _env = env_snapshot::EnvSnapshot::take();
    point_at_test_ledger();
    let db = open_ledger().await;
    let store = ResourceIntentStore::new(db.pool());
    let branch = unique_branch("preserved");
    let (intent, token) = seed_session_owned_zfs_workspace(&store, &branch).await;
    let workspace = TempDir::new().expect("workspace stand-in");

    // The decision a run makes at teardown, taken through the same CLI surface
    // `ah review` uses.
    let preserved = ah_command()
        .args([
            "agent",
            "workspace",
            "preserve",
            "--cleanup-token",
            &token,
            "--exec-path",
        ])
        .arg(workspace.path())
        .reliable_output()
        .expect("run `ah agent workspace preserve`");
    assert!(
        preserved.status.success(),
        "`ah agent workspace preserve` failed: {}{}",
        String::from_utf8_lossy(&preserved.stdout),
        String::from_utf8_lossy(&preserved.stderr)
    );
    let promoted = reread(&store, &intent).await;
    assert_eq!(
        promoted.resource_kind, "persistent-workspace-closure",
        "preserving must promote the durable intent, not merely print something"
    );

    let mut owner = SyntheticOwner::spawn();
    let baseline = store
        .branch_last_seen(&branch)
        .await
        .expect("read the branch heartbeat")
        .expect("seeded branch");
    let worker = spawn_heartbeat_worker(&branch, &owner, &token, workspace.path());
    await_worker_bound(&store, &branch, &baseline).await;

    owner.kill();
    let (success, output) = await_worker_exit(worker);
    assert!(
        success,
        "the worker must exit cleanly when it leaves a preserved workspace alone: {output}"
    );

    let after = reread(&store, &intent).await;
    assert_eq!(
        after.state,
        ResourceIntentState::Running,
        "owner death must not have started teardown of a preserved workspace (worker said: {output})"
    );
    assert_eq!(
        after.resource_kind, "persistent-workspace-closure",
        "the preservation must still be recorded after the owner is gone"
    );
}

/// **The anti-leak direction, which is the one most likely to break.** An
/// ordinary session-owned workspace is still torn down when its owner dies:
/// making preservation work must not make everything persistent.
#[tokio::test]
#[serial_test::serial(env)]
async fn a_session_owned_workspace_is_still_released_when_its_owner_dies() {
    let _env = env_snapshot::EnvSnapshot::take();
    point_at_test_ledger();
    let db = open_ledger().await;
    let store = ResourceIntentStore::new(db.pool());
    let branch = unique_branch("session-owned");
    let (intent, token) = seed_session_owned_zfs_workspace(&store, &branch).await;
    let workspace = TempDir::new().expect("workspace stand-in");

    let mut owner = SyntheticOwner::spawn();
    let baseline = store
        .branch_last_seen(&branch)
        .await
        .expect("read the branch heartbeat")
        .expect("seeded branch");
    let worker = spawn_heartbeat_worker(&branch, &owner, &token, workspace.path());
    await_worker_bound(&store, &branch, &baseline).await;

    owner.kill();
    let (_success, output) = await_worker_exit(worker);

    let after = reread(&store, &intent).await;
    assert_eq!(
        after.state,
        ResourceIntentState::Terminating,
        "owner death must still discharge a session-owned workspace's cleanup obligation; \
         the worker said: {output}"
    );
    assert_eq!(
        after.resource_kind, "workspace-closure",
        "nothing may promote an intent that was never preserved"
    );
}

/// A preserved workspace that no tool can find later would be a different bug.
/// It stays in the branch listing, its identity and R3-derived markers are
/// untouched, the reaper holds it instead of reclaiming it however long its
/// owner has been gone, and an explicit removal still reclaims it.
#[tokio::test]
#[serial_test::serial(env)]
async fn a_preserved_workspace_stays_discoverable_and_reclaimable() {
    let _env = env_snapshot::EnvSnapshot::take();
    point_at_test_ledger();
    let db = open_ledger().await;
    let store = ResourceIntentStore::new(db.pool());
    let branch = unique_branch("discoverable");
    let (intent, token) = seed_session_owned_zfs_workspace(&store, &branch).await;
    let workspace = TempDir::new().expect("workspace stand-in");

    let promoted =
        ah_cli::agent::workspace::preserve_workspace_past_owner(&token, workspace.path())
            .await
            .expect("preserve the workspace")
            .expect("a zfs: token must yield a promoted intent");

    // Identity is what every discovery path matches on: the planned name and
    // recorded identity are where `…-ah_branch_<branch>` lives (R3.1), and the
    // idempotency token is the `ah:lease-id` the substrate carries. Promotion
    // must not touch any of them, or an inventory sweep would stop recognizing
    // the clone as this intent's.
    assert_eq!(promoted.planned_name, intent.planned_name);
    assert_eq!(promoted.resource_identity, intent.resource_identity);
    assert_eq!(promoted.idempotency_token, intent.idempotency_token);
    assert_eq!(promoted.branch_id, intent.branch_id);
    assert!(zfs_intent_is_persistent(&promoted.resource_kind));
    // And the transport token still round-trips, so `ah branch rm`'s
    // token-from-intent derivation keeps naming the same closure.
    assert_eq!(
        ah_fs_snapshots::zfs_workspace_cleanup_token_from_intent(&promoted)
            .expect("derive the token from the promoted intent"),
        token,
        "promotion must not change the closure the intent authorizes"
    );

    // Still listed, with its ownership root intact.
    let listing = ah_command()
        .args(["branch", "resources", "--json"])
        .reliable_output()
        .expect("run `ah branch resources`");
    assert!(
        listing.status.success(),
        "`ah branch resources` failed: {}",
        String::from_utf8_lossy(&listing.stderr)
    );
    let listed = String::from_utf8_lossy(&listing.stdout);
    assert!(
        listed.contains(&branch),
        "a preserved workspace must stay visible to `ah branch resources`; got {listed}"
    );

    // The reaper holds it however stale its owner is...
    let long_dead = SystemTime::now() - Duration::from_secs(365 * 24 * 3600);
    assert_eq!(
        decide_zfs_intent_lease(
            &promoted.resource_kind,
            ResourceIntentState::Running,
            long_dead,
            None,
            SystemTime::now(),
            Duration::from_secs(24 * 3600),
            Duration::from_secs(60),
        ),
        ZfsOwnerLeaseDecision::Renew,
        "a preserved workspace must not become reclaimable just because its owner is gone"
    );
    // ...and releases it the moment removal is explicitly requested, which is
    // what `ah branch rm` does (its selection filters on provider and state, not
    // on resource kind, so a promoted intent is in scope).
    let terminating = store
        .mark_terminating(&promoted.id)
        .await
        .expect("an explicit removal must still be able to request teardown");
    assert_eq!(
        decide_zfs_intent_lease(
            &terminating.resource_kind,
            terminating.state,
            SystemTime::now(),
            None,
            SystemTime::now(),
            Duration::from_secs(24 * 3600),
            Duration::from_secs(60),
        ),
        ZfsOwnerLeaseDecision::Reclaimable,
        "explicit removal must still reclaim a preserved workspace"
    );
}

/// `--keep-workspaces` past process exit. The flag's whole job is to make
/// workspaces outlive the run, and the run's teardown is the last moment it can
/// act: keeping them means promoting them, not just declining to release them.
#[tokio::test]
#[serial_test::serial(env)]
async fn keep_workspaces_is_honoured_past_process_exit() {
    let _env = env_snapshot::EnvSnapshot::take();
    point_at_test_ledger();
    let db = open_ledger().await;
    let store = ResourceIntentStore::new(db.pool());
    let branch = unique_branch("keep-flag");
    let (intent, token) = seed_session_owned_zfs_workspace(&store, &branch).await;
    let workspace = TempDir::new().expect("workspace stand-in");
    let run_dir = TempDir::new().expect("run dir");
    let repo_root = TempDir::new().expect("repo root");

    cleanup_review_run_resources(
        &[ReviewWorkspaceCleanupTarget {
            reviewer: "reviewer-1".to_string(),
            session_id: None,
            exec_path: workspace.path().to_path_buf(),
            cleanup_token: Some(token),
            task_branch: None,
            base_commit: None,
            status_file: None,
            report_file: None,
            verdict: None,
        }],
        repo_root.path(),
        run_dir.path(),
        &ReviewRunLifetime::Finished,
        &ReviewerSessions::NoDaemon,
        true,
        false,
    )
    .await
    .expect("--keep-workspaces must never make teardown fail");

    assert_eq!(
        reread(&store, &intent).await.resource_kind,
        "persistent-workspace-closure",
        "--keep-workspaces must make the workspace outlive this process"
    );
}

/// The teardown refusal past process exit. When the caller's repository does not
/// hold a workspace's HEAD, `review_teardown_decision` refuses to release it —
/// and that refusal has to reach the owner-liveness worker too, or the run
/// refuses, exits, and the worker destroys the commits anyway.
#[tokio::test]
#[serial_test::serial(env)]
async fn a_refused_teardown_preserves_the_workspace_past_process_exit() {
    let _env = env_snapshot::EnvSnapshot::take();
    point_at_test_ledger();
    let db = open_ledger().await;
    let store = ResourceIntentStore::new(db.pool());
    let branch = unique_branch("refused");
    let (intent, token) = seed_session_owned_zfs_workspace(&store, &branch).await;

    // The fixture the refusal reads: a workspace with its OWN object store,
    // holding a commit the caller's repository has never seen. That is what a
    // cow-overlay reviewer workspace is.
    let fixtures = TempDir::new().expect("git fixtures");
    let repo_root = fixtures.path().join("caller");
    let workspace = fixtures.path().join("reviewer");
    git_init_with_commit(&repo_root);
    git(
        fixtures.path(),
        &[
            "clone",
            "--no-hardlinks",
            "--quiet",
            repo_root.to_str().expect("utf-8 path"),
            workspace.to_str().expect("utf-8 path"),
        ],
    );
    git(
        &workspace,
        &["checkout", "-q", "-b", "ah-review-reviewer-1"],
    );
    std::fs::write(workspace.join("fix.txt"), "the reviewer's only copy\n")
        .expect("write the reviewer's work");
    git(&workspace, &["add", "fix.txt"]);
    git(&workspace, &["commit", "-q", "-m", "security fix"]);

    let run_dir = TempDir::new().expect("run dir");
    let error = cleanup_review_run_resources(
        &[ReviewWorkspaceCleanupTarget {
            reviewer: "reviewer-1".to_string(),
            session_id: None,
            exec_path: workspace.clone(),
            cleanup_token: Some(token),
            task_branch: Some("ah-review-reviewer-1".to_string()),
            base_commit: None,
            status_file: None,
            report_file: None,
            verdict: None,
        }],
        &repo_root,
        run_dir.path(),
        &ReviewRunLifetime::Finished,
        &ReviewerSessions::NoDaemon,
        false,
        false,
    )
    .await
    .expect_err("releasing a workspace that holds the only copy must be refused");
    assert!(
        format!("{error:#}").contains("refused to release"),
        "unexpected teardown error: {error:#}"
    );

    assert_eq!(
        reread(&store, &intent).await.resource_kind,
        "persistent-workspace-closure",
        "a refused teardown must also make the workspace outlive this process"
    );
}

fn git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "ah test")
        .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
        .env("GIT_COMMITTER_NAME", "ah test")
        .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
        .reliable_output()
        .unwrap_or_else(|error| {
            panic!("git {args:?} in {} failed to start: {error}", dir.display())
        });
    assert!(
        output.status.success(),
        "git {args:?} in {} failed: {}{}",
        dir.display(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn git_init_with_commit(repo: &Path) {
    std::fs::create_dir_all(repo).expect("create repo dir");
    git(repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("README.md"), "base\n").expect("write base file");
    git(repo, &["add", "README.md"]);
    git(repo, &["commit", "-q", "-m", "base"]);
}
