// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cells for the *lifetime* of a reviewer's workspace: a sub-session's
//! resources belong to the run that allocated them, and nothing may release
//! them while that run is still going.
//!
//! ## Why this is a second rule and not a rephrasing of the first
//!
//! `review_teardown_decision` (pinned by `review_branch_collection.rs`) is an
//! invariant keyed on **content**: "do not destroy a commit this repository does
//! not have". It is exactly the right backstop, and it is blind to the case that
//! costs the most. A reviewer forty minutes into its work has committed nothing
//! yet, so its workspace HEAD is still the base commit the caller already holds,
//! and the invariant reads that — correctly, on its own terms — as "releasing
//! this loses nothing". Release it and the forty minutes are gone.
//!
//! The lifetime rule is keyed on **time** instead: while the run is going, every
//! workspace in it stays. The two are independent, both hold, and
//! `the_lifetime_rule_and_the_content_invariant_are_independent` below pins all
//! four combinations so neither can be deleted as redundant.
//!
//! ## Why a throwaway git repository is the right fixture
//!
//! The rule is about *when* a release is allowed, not about what a provider
//! does. `ah review cleanup` releases a workspace by running
//! `ah agent workspace cleanup --cleanup-token …` through `ah` itself, and a
//! debug build lets a test name a recorder in its place
//! (`ah_cli::review::cleanup::WORKSPACE_RELEASER_TEST_ENV`), so the recorder makes the log of
//! what would have been destroyed the ground truth — no ZFS, no daemon, no
//! agent. The workspaces are `git clone --no-hardlinks` copies for the same
//! reason as in `review_branch_collection.rs`: a separate object store is what a
//! cow-overlay workspace actually is.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::Command;

use ah_cli::detach::{owner_marker_path, write_owner_marker_for};
use ah_cli::review::{
    ReviewRunLifetime, ReviewTeardownDecision, ReviewerBranchToCollect, ReviewerSubSession,
    review_run_lifetime, review_teardown_decision,
};
use tempfile::TempDir;

/// Bring each reviewer's HEAD into the caller's repository as its task branch,
/// the way the review loop's collection step does it
/// (`collectReviewerBranches` in `ah-lib/loops/review-isolation.ts`, whose own
/// cells are `ah-lib/tests/review-collection.test.ts`).
///
/// A fixture step here, not the subject: since `ah review`'s loop body moved to
/// ah-lib, collection is the loop's and the teardown is still Rust's, and these
/// cells are about what the teardown decides once collection has — or has not —
/// run. The git call is the loop's own, so the state it leaves is the state a
/// real run leaves.
fn collect_like_the_review_loop(
    caller: &Path,
    reviewers: &[ReviewerBranchToCollect],
) -> FixtureCollection {
    let mut failures = Vec::new();
    for reviewer in reviewers {
        let Some(branch) = reviewer.task_branch.as_deref() else {
            continue;
        };
        let fetch = Command::new("git")
            .arg("-C")
            .arg(caller)
            .args(["fetch", "--no-tags", "--force"])
            .arg(&reviewer.exec_path)
            .arg(format!("HEAD:refs/heads/{branch}"))
            .output()
            .expect("failed to run git fetch");
        if !fetch.status.success() {
            failures.push(reviewer.reviewer.clone());
        }
    }
    FixtureCollection { failures }
}

/// What [`collect_like_the_review_loop`] achieved.
struct FixtureCollection {
    failures: Vec<String>,
}

impl FixtureCollection {
    fn failed(&self) -> bool {
        !self.failures.is_empty()
    }
}

fn ah_bin() -> PathBuf {
    PathBuf::from(option_env!("CARGO_BIN_EXE_ah").unwrap_or("target/debug/ah"))
}

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap_or_else(|error| panic!("failed to run git {args:?} in {}: {error}", dir.display()));
    assert!(
        output.status.success(),
        "git {args:?} in {} failed: {}{}",
        dir.display(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// The caller's repository: the one `ah review` runs in.
fn caller_repo(root: &Path) -> PathBuf {
    let repo = root.join("caller");
    std::fs::create_dir_all(&repo).expect("create caller repo dir");
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.email", "caller@test.invalid"]);
    git(&repo, &["config", "user.name", "Caller"]);
    git(&repo, &["config", "commit.gpgsign", "false"]);
    std::fs::write(repo.join("subject.txt"), "the code under review\n").expect("seed file");
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-qm", "base"]);
    repo
}

/// A reviewer workspace with its own object store, as a cow-overlay workspace
/// has.
fn reviewer_workspace(root: &Path, caller: &Path, name: &str, branch: &str) -> PathBuf {
    let workspace = root.join(name);
    let status = Command::new("git")
        .args(["clone", "--no-hardlinks", "-q"])
        .arg(caller)
        .arg(&workspace)
        .status()
        .expect("failed to run git clone");
    assert!(status.success(), "cloning {name} failed");
    git(
        &workspace,
        &["config", "user.email", "reviewer@test.invalid"],
    );
    git(&workspace, &["config", "user.name", "Reviewer"]);
    git(&workspace, &["config", "commit.gpgsign", "false"]);
    git(&workspace, &["checkout", "-q", "-b", branch]);
    workspace
}

fn commit_fix(workspace: &Path, message: &str) -> String {
    let file = workspace.join("fix.txt");
    let existing = std::fs::read_to_string(&file).unwrap_or_default();
    std::fs::write(&file, format!("{existing}{message}\n")).expect("write the reviewer's fix");
    git(workspace, &["add", "."]);
    git(workspace, &["commit", "-qm", message]);
    git(workspace, &["rev-parse", "HEAD"])
}

fn to_collect(reviewer: &str, workspace: &Path, branch: &str) -> ReviewerBranchToCollect {
    ReviewerBranchToCollect {
        reviewer: reviewer.to_string(),
        exec_path: workspace.to_path_buf(),
        task_branch: Some(branch.to_string()),
    }
}

/// One reviewer as the fixture describes it to the manifest.
struct FixtureReviewer {
    reviewer: String,
    workspace: PathBuf,
    branch: String,
    token: String,
    /// Whether this reviewer recorded an exit status, i.e. whether its
    /// sub-session has stopped.
    stopped: bool,
    /// Whether the manifest names the status file explicitly. A manifest written
    /// before the lifetime rule does not, and the path has to be derived from
    /// the run directory instead.
    manifest_names_status_file: bool,
}

/// The run directory `ah review cleanup` is pointed at: a manifest, a private
/// `ah` replaced by a recorder, and one status file per stopped reviewer.
///
/// Returns the recorder's log path.
fn review_run_dir(root: &Path, caller: &Path, reviewers: &[FixtureReviewer]) -> (PathBuf, PathBuf) {
    let run_dir = caller.join("target").join("ah-review").join("lifetime-guard");
    std::fs::create_dir_all(&run_dir).expect("create run dir");

    // Every workspace release goes through the releasing `ah`, so a recorder in
    // its place (`WORKSPACE_RELEASER_TEST_ENV`, see `run_ah_review`) is the
    // ground truth about what was destroyed.
    let invocations = root.join("workspace-cleanup-invocations.log");
    let fake_ah = root.join("workspace-releaser");
    std::fs::write(
        &fake_ah,
        format!(
            "#!/bin/sh\necho \"$@\" >> {}\nexit 0\n",
            invocations.display()
        ),
    )
    .expect("write the fake ah");
    let mut permissions = std::fs::metadata(&fake_ah).expect("stat the fake ah").permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o755);
    std::fs::set_permissions(&fake_ah, permissions).expect("make the fake ah executable");

    let base = git(caller, &["rev-parse", "HEAD"]);
    let manifest = reviewers
        .iter()
        .map(|reviewer| {
            let status_file = status_file_path(&run_dir, &reviewer.reviewer);
            if reviewer.stopped {
                std::fs::write(&status_file, "0\n").expect("write the reviewer's status file");
            }
            let mut entry = serde_json::json!({
                "reviewer": reviewer.reviewer,
                "workspace": reviewer.workspace,
                "cleanupToken": reviewer.token,
                "workingCopy": "cow-overlay",
                "provider": "zfs",
                "taskBranch": reviewer.branch,
                "baseCommit": base,
            });
            if reviewer.manifest_names_status_file {
                entry["statusFile"] = serde_json::json!(status_file);
            }
            entry
        })
        .collect::<Vec<_>>();
    std::fs::write(
        run_dir.join("parallel-reviewers.json"),
        serde_json::to_string_pretty(&manifest).expect("encode the manifest"),
    )
    .expect("write the manifest");

    (run_dir, invocations)
}

/// Where a run records one reviewer's exit status. Spelled out here rather than
/// imported so the fixture pins the name the run has always used, which is what
/// a manifest without a `statusFile` has to be able to fall back to.
fn status_file_path(run_dir: &Path, reviewer: &str) -> PathBuf {
    run_dir.join(format!("ah-review-{reviewer}.status"))
}

struct CleanupOutput {
    success: bool,
    stdout: String,
    stderr: String,
    released: String,
}

impl CleanupOutput {
    fn all(&self) -> String {
        format!("{}\n{}", self.stdout, self.stderr)
    }
}

/// A live process that owns a fixture run: neither this test process nor —
/// since this test process is the parent of every `ah` it runs — an ancestor
/// of the `ah` that reads the marker. Killed and reaped on drop.
struct LiveOwner(std::process::Child);

impl LiveOwner {
    fn spawn() -> Self {
        Self(
            Command::new("sleep")
                .arg("120")
                .spawn()
                .expect("spawn a stand-in for the owning `ah review` process"),
        )
    }

    fn pid(&self) -> u32 {
        self.0.id()
    }
}

impl Drop for LiveOwner {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn run_review_cleanup(root: &Path, caller: &Path, run_dir: &Path, log: &Path) -> CleanupOutput {
    run_ah_review(root, caller, &["review", "cleanup"], &[run_dir], log)
}

fn run_ah_review(
    root: &Path,
    caller: &Path,
    subcommand: &[&str],
    paths: &[&Path],
    log: &Path,
) -> CleanupOutput {
    run_ah_review_with_env(root, caller, subcommand, paths, log, &[])
}

fn run_ah_review_with_env(
    root: &Path,
    caller: &Path,
    subcommand: &[&str],
    paths: &[&Path],
    log: &Path,
    env: &[(&str, &str)],
) -> CleanupOutput {
    let home = root.join("home");
    std::fs::create_dir_all(&home).expect("create a private HOME");
    let output = Command::new(ah_bin())
        .current_dir(caller)
        .args(subcommand)
        .args(paths)
        .envs(env.iter().copied())
        .env("HOME", &home)
        .env("AH_HOME", &home)
        .env(
            ah_cli::review::cleanup::WORKSPACE_RELEASER_TEST_ENV,
            root.join("workspace-releaser"),
        )
        .output()
        .unwrap_or_else(|error| panic!("failed to run ah {subcommand:?}: {error}"));
    CleanupOutput {
        success: output.status.success(),
        stdout: String::from_utf8_lossy(&output.stdout).to_string(),
        stderr: String::from_utf8_lossy(&output.stderr).to_string(),
        released: std::fs::read_to_string(log).unwrap_or_default(),
    }
}

/// Two reviewers, both of whose work is already in the caller's repository, so
/// the content invariant would release both. One of them is still running.
/// Neither workspace may be released.
///
/// The peer is the point. `security-secrets` finished, was collected, and holds
/// nothing the caller lacks — every reason the old code had for destroying it is
/// still true. It stays because `security-injection` is still going: releasing a
/// clone tears down substrate its live peers share (a ZFS clone's origin
/// snapshot), and the branch the coordinator merge has not run on yet.
#[test]
fn no_workspace_is_released_while_a_peer_reviewer_is_still_running() {
    let root = TempDir::new().expect("tempdir");
    let caller = caller_repo(root.path());

    let done_branch = "ah-review-security-secrets-f5082bd8";
    let done = reviewer_workspace(root.path(), &caller, "security-secrets", done_branch);
    commit_fix(&done, "fix the secret leak");
    let going_branch = "ah-review-security-injection-7a7d9073";
    let going = reviewer_workspace(root.path(), &caller, "security-injection", going_branch);
    commit_fix(&going, "fix the injection");

    // Both are collected, so the content invariant says "release" for both: the
    // lifetime rule is the only thing left that can refuse.
    let report = collect_like_the_review_loop(
        &caller,
        &[
            to_collect("security-secrets", &done, done_branch),
            to_collect("security-injection", &going, going_branch),
        ],
    );
    assert!(!report.failed(), "the fixture's collection must succeed");
    for (reviewer, workspace, branch) in [
        ("security-secrets", &done, done_branch),
        ("security-injection", &going, going_branch),
    ] {
        assert_eq!(
            review_teardown_decision(&caller, &to_collect(reviewer, workspace, branch)),
            ReviewTeardownDecision::Release,
            "{reviewer}'s workspace must be releasable as far as the CONTENT invariant is \
             concerned, or this cell would pass for the wrong reason"
        );
    }

    let (run_dir, log) = review_run_dir(
        root.path(),
        &caller,
        &[
            FixtureReviewer {
                reviewer: "security-secrets".to_string(),
                workspace: done.clone(),
                branch: done_branch.to_string(),
                token: "zfs:cow-v2:10:snapshot::clone-secrets".to_string(),
                stopped: true,
                manifest_names_status_file: true,
            },
            FixtureReviewer {
                reviewer: "security-injection".to_string(),
                workspace: going.clone(),
                branch: going_branch.to_string(),
                token: "zfs:cow-v2:10:snapshot::clone-injection".to_string(),
                stopped: false,
                manifest_names_status_file: true,
            },
        ],
    );
    // The run is still going: its owner marker names a live process that is
    // neither the `ah` child that will read it nor one of that child's
    // ancestors (a run's own process tree may tear the run down).
    let owner = LiveOwner::spawn();
    write_owner_marker_for(&run_dir, owner.pid(), None)
        .expect("claim the run directory for a live owner");

    let cleanup = run_review_cleanup(root.path(), &caller, &run_dir, &log);

    assert!(
        !cleanup.success,
        "refusing to release a live run's workspaces is a failure the operator must see:\n{}",
        cleanup.all()
    );
    assert!(
        cleanup.all().contains("security-injection"),
        "the refusal must name the reviewer that is still going:\n{}",
        cleanup.all()
    );
    assert!(
        !cleanup.released.contains("clone-injection"),
        "the running reviewer's workspace must not be released: {:?}",
        cleanup.released
    );
    assert!(
        !cleanup.released.contains("clone-secrets"),
        "the FINISHED reviewer's workspace must not be released either while a peer is still \
         going — that is the whole rule: {:?}\n{}",
        cleanup.released,
        cleanup.all()
    );
    assert!(
        done.join(".git").exists() && going.join(".git").exists(),
        "both workspaces must still be on disk"
    );
    // Nothing else in the run may be torn down early either: the temporary
    // review branches are what a hand-resolved merge needs.
    for branch in [done_branch, going_branch] {
        assert!(
            !git(&caller, &["branch", "--list", branch]).is_empty(),
            "{branch} must survive a refused cleanup"
        );
    }
}

/// Once the run is finished, every workspace is released. The rule must not
/// become a way to leak clones.
#[test]
fn every_workspace_is_released_once_the_run_is_finished() {
    let root = TempDir::new().expect("tempdir");
    let caller = caller_repo(root.path());

    let first_branch = "ah-review-security-secrets-f5082bd8";
    let first = reviewer_workspace(root.path(), &caller, "security-secrets", first_branch);
    commit_fix(&first, "fix the secret leak");
    let second_branch = "ah-review-security-injection-7a7d9073";
    let second = reviewer_workspace(root.path(), &caller, "security-injection", second_branch);
    commit_fix(&second, "fix the injection");

    let report = collect_like_the_review_loop(
        &caller,
        &[
            to_collect("security-secrets", &first, first_branch),
            to_collect("security-injection", &second, second_branch),
        ],
    );
    assert!(!report.failed(), "the fixture's collection must succeed");

    let (run_dir, log) = review_run_dir(
        root.path(),
        &caller,
        &[
            FixtureReviewer {
                reviewer: "security-secrets".to_string(),
                workspace: first.clone(),
                branch: first_branch.to_string(),
                token: "zfs:cow-v2:10:snapshot::clone-secrets".to_string(),
                stopped: true,
                manifest_names_status_file: true,
            },
            FixtureReviewer {
                reviewer: "security-injection".to_string(),
                workspace: second.clone(),
                branch: second_branch.to_string(),
                token: "zfs:cow-v2:10:snapshot::clone-injection".to_string(),
                stopped: true,
                manifest_names_status_file: true,
            },
        ],
    );
    // A finished run leaves no live owner behind. The run's `finish` step
    // removes the marker once it is done with its resources, and a run that was
    // killed before it got there leaves one naming a process that is gone —
    // which reads the same way, on purpose.
    assert!(
        !owner_marker_path(&run_dir).exists(),
        "a finished run's directory must have no live owner marker"
    );

    let cleanup = run_review_cleanup(root.path(), &caller, &run_dir, &log);

    assert!(
        cleanup.success,
        "a finished run's workspaces must be released:\n{}",
        cleanup.all()
    );
    for token in ["clone-secrets", "clone-injection"] {
        assert!(
            cleanup.released.contains(token),
            "{token} was never released — the lifetime rule has turned into a leak: {:?}\n{}",
            cleanup.released,
            cleanup.all()
        );
    }
}

/// A marker whose pid has been recycled into a different process must not hold a
/// finished run's workspaces forever.
///
/// This is the leak the rule could most plausibly become: the marker survives a
/// `SIGKILL`ed run, so if a live-looking pid were enough, every clone of every
/// crashed run would be unreclaimable until someone deleted a file by hand. The
/// recorded start time is what distinguishes "this pid is my owner" from "this
/// pid is somebody else now".
#[test]
fn a_recycled_owner_pid_does_not_strand_a_finished_runs_workspaces() {
    let root = TempDir::new().expect("tempdir");
    let caller = caller_repo(root.path());

    let branch = "ah-review-security-secrets-f5082bd8";
    let workspace = reviewer_workspace(root.path(), &caller, "security-secrets", branch);
    commit_fix(&workspace, "fix the secret leak");
    let report = collect_like_the_review_loop(
        &caller,
        &[to_collect("security-secrets", &workspace, branch)],
    );
    assert!(!report.failed(), "the fixture's collection must succeed");

    let (run_dir, log) = review_run_dir(
        root.path(),
        &caller,
        &[FixtureReviewer {
            reviewer: "security-secrets".to_string(),
            workspace: workspace.clone(),
            branch: branch.to_string(),
            token: "zfs:cow-v2:10:snapshot::clone-secrets".to_string(),
            stopped: true,
            manifest_names_status_file: true,
        }],
    );
    // A live pid, but not the process that wrote the marker: start time 1 is
    // before any process on a running machine.
    let owner = LiveOwner::spawn();
    write_owner_marker_for(&run_dir, owner.pid(), Some(1))
        .expect("write a recycled-pid owner marker");

    let cleanup = run_review_cleanup(root.path(), &caller, &run_dir, &log);

    assert!(
        cleanup.success,
        "a run whose owner pid was recycled is finished, and its workspaces must be released:\n{}",
        cleanup.all()
    );
    assert!(
        cleanup.released.contains("clone-secrets"),
        "the workspace was stranded by a stale marker: {:?}\n{}",
        cleanup.released,
        cleanup.all()
    );
}

/// An interrupted run reaches the release path, and the content invariant is
/// what carves out the one workspace that must survive it.
///
/// This is the shape of a real interrupted ZFS run: the panes were killed, so
/// one reviewer never recorded an exit status, and its manifest predates
/// `statusFile` so the status path has to be derived. The owner process is gone,
/// which is what makes the run finished — refusing here because a status file is
/// missing would leak every clone of every crashed run. `security-injection`
/// committed and was never collected, so the invariant preserves it; everything
/// else is released.
#[test]
fn an_interrupted_run_still_releases_except_where_the_invariant_preserves() {
    let root = TempDir::new().expect("tempdir");
    let caller = caller_repo(root.path());

    let collected_branch = "ah-review-security-secrets-f5082bd8";
    let collected = reviewer_workspace(root.path(), &caller, "security-secrets", collected_branch);
    commit_fix(&collected, "fix the secret leak");
    let uncollected_branch = "ah-review-security-injection-7a7d9073";
    let uncollected = reviewer_workspace(
        root.path(),
        &caller,
        "security-injection",
        uncollected_branch,
    );
    let orphaned_fix = commit_fix(&uncollected, "fix the injection");

    let report = collect_like_the_review_loop(
        &caller,
        &[to_collect("security-secrets", &collected, collected_branch)],
    );
    assert!(!report.failed(), "the fixture's collection must succeed");

    let (run_dir, log) = review_run_dir(
        root.path(),
        &caller,
        &[
            FixtureReviewer {
                reviewer: "security-secrets".to_string(),
                workspace: collected.clone(),
                branch: collected_branch.to_string(),
                token: "zfs:cow-v2:10:snapshot::clone-secrets".to_string(),
                stopped: true,
                manifest_names_status_file: false,
            },
            FixtureReviewer {
                reviewer: "security-injection".to_string(),
                workspace: uncollected.clone(),
                branch: uncollected_branch.to_string(),
                token: "zfs:cow-v2:10:snapshot::clone-injection".to_string(),
                // Its pane was killed: it never got to record an exit status.
                stopped: false,
                manifest_names_status_file: false,
            },
        ],
    );

    // Nothing wrote an owner marker, because the run's process is gone. That is
    // what makes the run finished; a missing status file must not be allowed to
    // mean "still going" forever.
    assert!(
        !owner_marker_path(&run_dir).exists(),
        "an interrupted run whose process is gone must not look live"
    );

    let cleanup = run_review_cleanup(root.path(), &caller, &run_dir, &log);

    assert!(
        !cleanup.success,
        "a preserved workspace is a failure the operator must see:\n{}",
        cleanup.all()
    );
    assert!(
        cleanup.released.contains("clone-secrets"),
        "an interrupted run must still reach the release path: {:?}\n{}",
        cleanup.released,
        cleanup.all()
    );
    assert!(
        !cleanup.released.contains("clone-injection"),
        "the invariant must preserve the workspace holding the only copy of a fix: {:?}",
        cleanup.released
    );
    assert!(
        cleanup.all().contains("security-injection"),
        "the refusal must name the reviewer whose work would be lost:\n{}",
        cleanup.all()
    );
    assert_eq!(
        git(&uncollected, &["rev-parse", "HEAD"]),
        orphaned_fix,
        "the preserved workspace must still hold its commit"
    );
}

/// Neither rule subsumes the other, in all four combinations.
///
/// This is the cell that stops a future reader from deleting one of them as
/// redundant. The two disagree in both directions:
///
/// * collected work + a live run → the content invariant releases, the lifetime
///   rule refuses. Only the lifetime rule protects the un-committed work of the
///   peer that is still going.
/// * uncollected work + a finished run → the lifetime rule releases, the content
///   invariant refuses. Only the invariant protects a commit that exists nowhere
///   else after the run has died.
#[test]
fn the_lifetime_rule_and_the_content_invariant_are_independent() {
    let root = TempDir::new().expect("tempdir");
    let caller = caller_repo(root.path());

    let collected_branch = "ah-review-security-secrets-f5082bd8";
    let collected = reviewer_workspace(root.path(), &caller, "security-secrets", collected_branch);
    commit_fix(&collected, "fix the secret leak");
    let uncollected_branch = "ah-review-security-injection-7a7d9073";
    let uncollected = reviewer_workspace(
        root.path(),
        &caller,
        "security-injection",
        uncollected_branch,
    );
    commit_fix(&uncollected, "fix the injection");
    let report = collect_like_the_review_loop(
        &caller,
        &[to_collect("security-secrets", &collected, collected_branch)],
    );
    assert!(!report.failed(), "the fixture's collection must succeed");

    // The content invariant, asked of each workspace. It knows nothing about
    // when the run is.
    assert_eq!(
        review_teardown_decision(
            &caller,
            &to_collect("security-secrets", &collected, collected_branch)
        ),
        ReviewTeardownDecision::Release,
        "collected work is releasable as far as content goes"
    );
    assert!(
        matches!(
            review_teardown_decision(
                &caller,
                &to_collect("security-injection", &uncollected, uncollected_branch)
            ),
            ReviewTeardownDecision::Preserve { .. }
        ),
        "uncollected work is not releasable as far as content goes"
    );

    // The lifetime rule, asked of the run. It knows nothing about what the
    // workspaces hold — it is not even given them.
    let live = root.path().join("live-run");
    let finished = root.path().join("finished-run");
    for dir in [&live, &finished] {
        std::fs::create_dir_all(dir).expect("create a run dir");
    }
    // A live owner that is not this process: `review_run_lifetime` treats a
    // marker naming the asking process as "I am the owner, I already know", so
    // the fixture needs a genuine third party.
    let mut owner = Command::new("sleep")
        .arg("60")
        .spawn()
        .expect("spawn a stand-in for the owning `ah review` process");
    write_owner_marker_for(&live, owner.id(), None).expect("claim the live run directory");
    let sub_sessions = vec![
        ReviewerSubSession {
            reviewer: "security-secrets".to_string(),
            status_file: live.join("ah-review-security-secrets.status"),
        },
        ReviewerSubSession {
            reviewer: "security-injection".to_string(),
            status_file: live.join("ah-review-security-injection.status"),
        },
    ];
    std::fs::write(&sub_sessions[0].status_file, "0\n").expect("the first reviewer stopped");

    assert_eq!(
        review_run_lifetime(&live, &sub_sessions),
        ReviewRunLifetime::Running {
            reviewers_still_going: vec!["security-injection".to_string()],
        },
        "a run with a live owner is running, and names who has not stopped"
    );
    assert_eq!(
        review_run_lifetime(&finished, &[]),
        ReviewRunLifetime::Finished,
        "a run with no live owner is finished, whatever its reviewers recorded"
    );

    // …and the two verdicts cross. Neither is derivable from the other.
    assert_eq!(
        review_run_lifetime(&live, &sub_sessions[..1]),
        ReviewRunLifetime::Running {
            reviewers_still_going: Vec::new(),
        },
        "a live run whose every reviewer has stopped is still the run's to finish"
    );

    owner.kill().expect("stop the stand-in owner");
    owner.wait().expect("reap the stand-in owner");
    assert_eq!(
        review_run_lifetime(&live, &sub_sessions),
        ReviewRunLifetime::Finished,
        "the same directory is finished once its owner is gone, which is what stops the lifetime \
         rule from becoming a leak"
    );
}

/// `ah review cleanup-orphans` must leave a running review alone — its
/// workspaces, and the `ah-review-*` branches its phase-2 sweep would otherwise
/// force-delete.
///
/// A live run's manifest is byte-identical to a dead one's, so the sweep used to
/// tear down the ZFS clones of a review that was still working. Phase 2 is worse
/// still: it matches on the `ah-review-` prefix alone and removes what it finds
/// with `git worktree remove --force` and `git branch -D`, which includes the
/// branch a live run has just collected — for a reviewer whose only copy of its
/// fix that branch now is. Neither may run while a run under the swept root is
/// going, and the sweep has to say so rather than fail.
#[test]
fn cleanup_orphans_leaves_a_live_run_and_its_collected_branches_alone() {
    let root = TempDir::new().expect("tempdir");
    let caller = caller_repo(root.path());

    let branch = "ah-review-security-secrets-f5082bd8";
    let workspace = reviewer_workspace(root.path(), &caller, "security-secrets", branch);
    let fix = commit_fix(&workspace, "fix the secret leak");
    // Already collected: the branch in the caller is now a copy of the fix, and
    // is exactly what phase 2 would delete.
    let report = collect_like_the_review_loop(
        &caller,
        &[to_collect("security-secrets", &workspace, branch)],
    );
    assert!(!report.failed(), "the fixture's collection must succeed");
    assert_eq!(git(&caller, &["rev-parse", branch]), fix);

    let going_branch = "ah-review-security-injection-7a7d9073";
    let going = reviewer_workspace(root.path(), &caller, "security-injection", going_branch);

    let (run_dir, log) = review_run_dir(
        root.path(),
        &caller,
        &[
            FixtureReviewer {
                reviewer: "security-secrets".to_string(),
                workspace: workspace.clone(),
                branch: branch.to_string(),
                token: "zfs:cow-v2:10:snapshot::clone-secrets".to_string(),
                stopped: true,
                manifest_names_status_file: true,
            },
            FixtureReviewer {
                reviewer: "security-injection".to_string(),
                workspace: going.clone(),
                branch: going_branch.to_string(),
                token: "zfs:cow-v2:10:snapshot::clone-injection".to_string(),
                stopped: false,
                manifest_names_status_file: true,
            },
        ],
    );
    let owner = LiveOwner::spawn();
    write_owner_marker_for(&run_dir, owner.pid(), None)
        .expect("claim the run directory for a live owner");
    let sweep_root = run_dir.parent().expect("the review root").to_path_buf();

    let swept = run_ah_review(
        root.path(),
        &caller,
        &["review", "cleanup-orphans", "--root"],
        &[&sweep_root],
        &log,
    );

    assert!(
        swept.success,
        "a live run is not an orphan, and skipping it is not an error:\n{}",
        swept.all()
    );
    assert!(
        swept.all().contains("Skipping"),
        "the sweep must say what it left alone:\n{}",
        swept.all()
    );
    assert!(
        swept.released.is_empty(),
        "the sweep released a live run's workspaces: {:?}\n{}",
        swept.released,
        swept.all()
    );
    assert_eq!(
        git(&caller, &["rev-parse", branch]),
        fix,
        "the collected branch — possibly the only copy of that fix — must survive the sweep"
    );
    assert!(
        workspace.join(".git").exists() && going.join(".git").exists(),
        "both workspaces must still be on disk"
    );
}

// ---------------------------------------------------------------------------
// A reviewer is a daemon session, and outlives a killed run
// ---------------------------------------------------------------------------

/// A daemon stand-in serving the two session routes the release path uses:
/// `GET /api/v1/sessions/{id}` reads `running` until the session is cancelled,
/// and `DELETE /api/v1/sessions/{id}` cancels it. Each cancel is appended to
/// `log` — the releaser's log — so the log's order is the order things
/// happened in. Returns the base URL; the server lives as long as the test.
fn fake_daemon(log: PathBuf) -> String {
    use axum::Router;
    use axum::extract::{Path as UrlPath, State};
    use axum::routing::get;
    use std::sync::{Arc, Mutex};

    let cancelled = Arc::new(Mutex::new(Vec::<String>::new()));
    let (address_tx, address_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        runtime.block_on(async move {
            let app = Router::new()
                .route(
                    "/api/v1/sessions/:id",
                    get(
                        |State((cancelled, _)): State<(Arc<Mutex<Vec<String>>>, PathBuf)>,
                         UrlPath(id): UrlPath<String>| async move {
                            let status = if cancelled.lock().expect("lock").contains(&id) {
                                "cancelled"
                            } else {
                                "running"
                            };
                            axum::Json(serde_json::json!({ "id": id, "status": status }))
                        },
                    )
                    .delete(
                        |State((cancelled, log)): State<(Arc<Mutex<Vec<String>>>, PathBuf)>,
                         UrlPath(id): UrlPath<String>| async move {
                            use std::io::Write as _;
                            let mut file = std::fs::OpenOptions::new()
                                .create(true)
                                .append(true)
                                .open(&log)
                                .expect("open the log");
                            writeln!(file, "session cancel {id}").expect("log the cancel");
                            cancelled.lock().expect("lock").push(id);
                            axum::http::StatusCode::NO_CONTENT
                        },
                    ),
                )
                .with_state((cancelled, log));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
            address_tx.send(listener.local_addr().expect("address")).expect("send");
            axum::serve(listener, app).await.expect("serve");
        });
    });
    let address = address_rx.recv().expect("the fake daemon's address");
    format!("http://{address}")
}

/// Write a session id into each manifest entry, as the review loop records it.
fn record_session_ids(run_dir: &Path, ids: &[&str]) {
    let manifest = run_dir.join("parallel-reviewers.json");
    let mut entries: Vec<serde_json::Value> =
        serde_json::from_str(&std::fs::read_to_string(&manifest).expect("read the manifest"))
            .expect("parse the manifest");
    for (entry, id) in entries.iter_mut().zip(ids) {
        entry["sessionId"] = serde_json::json!(id);
    }
    std::fs::write(
        &manifest,
        serde_json::to_string_pretty(&entries).expect("encode"),
    )
    .expect("write the manifest");
}

/// The run's owner was SIGKILLed: no live owner marker, so the run reads
/// finished — but the reviewer was a daemon session, which the kill did not
/// stop. `ah review cleanup` must cancel the session through the daemon, and
/// see it terminal, BEFORE it releases the workspace.
#[test]
fn a_killed_runs_live_reviewer_session_is_stopped_before_its_workspace_is_released() {
    let root = TempDir::new().expect("tempdir");
    let caller = caller_repo(root.path());
    let branch = "ah-review-security-secrets-5e55a0aa";
    let workspace = reviewer_workspace(root.path(), &caller, "security-secrets", branch);
    let (run_dir, log) = review_run_dir(
        root.path(),
        &caller,
        &[FixtureReviewer {
            reviewer: "security-secrets".to_string(),
            workspace,
            branch: branch.to_string(),
            token: "zfs:cow-v2:10:snapshot::clone-secrets".to_string(),
            // A killed run never recorded the reviewer's exit.
            stopped: false,
            manifest_names_status_file: true,
        }],
    );
    record_session_ids(&run_dir, &["s-live-reviewer"]);
    let daemon = fake_daemon(log.clone());

    let cleanup = run_ah_review_with_env(
        root.path(),
        &caller,
        &["review", "cleanup"],
        &[&run_dir],
        &log,
        &[("AH_API_BASE_URL", &daemon)],
    );

    assert!(cleanup.success, "{}", cleanup.all());
    let lines: Vec<&str> = cleanup.released.lines().collect();
    let cancel = lines
        .iter()
        .position(|line| *line == "session cancel s-live-reviewer")
        .unwrap_or_else(|| {
            panic!(
                "the live session was never cancelled: {lines:?}\n{}",
                cleanup.all()
            )
        });
    let release =
        lines.iter().position(|line| line.contains("clone-secrets")).unwrap_or_else(|| {
            panic!(
                "the workspace was never released: {lines:?}\n{}",
                cleanup.all()
            )
        });
    assert!(
        cancel < release,
        "the workspace was released before its reviewer's session was stopped: {lines:?}"
    );
}

/// When the daemon cannot say whether a reviewer is still running, its
/// workspace is kept and the cleanup fails naming the session — never a
/// release under what may be a live agent.
#[test]
fn a_reviewer_whose_session_cannot_be_confirmed_stopped_keeps_its_workspace() {
    let root = TempDir::new().expect("tempdir");
    let caller = caller_repo(root.path());
    let branch = "ah-review-security-injection-0dd5e551";
    let workspace = reviewer_workspace(root.path(), &caller, "security-injection", branch);
    let (run_dir, log) = review_run_dir(
        root.path(),
        &caller,
        &[FixtureReviewer {
            reviewer: "security-injection".to_string(),
            workspace: workspace.clone(),
            branch: branch.to_string(),
            token: "zfs:cow-v2:10:snapshot::clone-injection".to_string(),
            stopped: false,
            manifest_names_status_file: true,
        }],
    );
    record_session_ids(&run_dir, &["s-unknown-state"]);
    // A port nothing listens on: the daemon is configured and unreachable.
    let closed = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let unreachable = format!("http://{}", closed.local_addr().expect("address"));
    drop(closed);

    let cleanup = run_ah_review_with_env(
        root.path(),
        &caller,
        &["review", "cleanup"],
        &[&run_dir],
        &log,
        &[("AH_API_BASE_URL", &unreachable)],
    );

    assert!(
        !cleanup.success,
        "the refusal must fail the cleanup:\n{}",
        cleanup.all()
    );
    assert!(
        cleanup.all().contains("s-unknown-state"),
        "the refusal must name the session:\n{}",
        cleanup.all()
    );
    assert!(
        cleanup.released.is_empty(),
        "a workspace was released under a reviewer that may still be running: {:?}",
        cleanup.released
    );
    assert!(
        workspace.join(".git").exists(),
        "the workspace must still be on disk"
    );
}
