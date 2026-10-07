// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cells for `ah review`'s reviewer-branch collection, the step whose absence
//! destroyed a real security fix
//! (`issues/2026-09-28-ah-review-never-collects-reviewer-branches-from-isolated-workspaces.org`).
//!
//! ## Why two throwaway repositories are the right fixture
//!
//! The defect is a property of the *object store*, not of ZFS. A reviewer
//! working in a `--working-copy cow-overlay` workspace has its own `.git`, so
//! its commits are commits the caller's repository has never seen; a reviewer
//! in a `git worktree` shares the caller's store, which is why the same code
//! looked correct for years. A `git clone --no-hardlinks` reproduces exactly
//! that distinction — separate refs, separate objects, reachable only through a
//! path — so these cells pin the behaviour without a snapshot provider, a
//! daemon, or an agent.
//!
//! ## What each cell pins
//!
//! * a reviewer that committed has its commit in the **caller's** repository
//!   after collection, and teardown is refused until that is true;
//! * a reviewer that committed nothing still gets a branch, which merges as a
//!   no-op and is distinguishable from a failed fetch;
//! * one reviewer's failure leaves the others collected and is recorded in the
//!   run's outcome rather than warned into a log;
//! * a run whose merge failed does not report `succeeded`, and its summary
//!   names the part that failed;
//! * `ah review cleanup` refuses to release a workspace whose commits are not
//!   in the caller's repository yet — driven through the real binary, so the
//!   guard is pinned where it is wired in rather than only where it is decided.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::Command;

use ah_cli::review::{
    ReviewTeardownDecision, ReviewerBranchToCollect, collect_reviewer_branches,
    review_run_owned_steps, review_teardown_decision,
};
use ah_cli::session_report::finish_report;
use ah_notification_routing::{FinishedRun, TerminalOutcome, WorkerVerdict, finished_summary};
use tempfile::TempDir;

fn ah_bin() -> PathBuf {
    PathBuf::from(option_env!("CARGO_BIN_EXE_ah").unwrap_or("target/debug/ah"))
}

/// Run git in `dir` and return its stdout, panicking with git's own words when
/// it fails: a fixture that half-builds a repository produces assertions about
/// the wrong thing.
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

/// Whether `rev` names an object `dir` actually has. Used instead of `git(...)`
/// where absence is the expected answer.
///
/// Peeled to `^{commit}` deliberately: `git rev-parse --verify` echoes a full
/// 40-hex id back without checking that the repository holds it, so the
/// unpeeled form would report every commit as present and make the absence
/// assertions vacuous.
fn resolves(dir: &Path, rev: &str) -> bool {
    Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "--verify", "--quiet"])
        .arg(format!("{rev}^{{commit}}"))
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

/// The caller's repository: the one `ah review` runs in and the one a
/// reviewer's fixes have to reach.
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

/// A reviewer workspace with its **own** object store, as a cow-overlay
/// workspace has: `--no-hardlinks` so no objects are shared behind the
/// fixture's back, with the reviewer's task branch checked out the way
/// `prepare_task_branch_in_workspace` leaves it.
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

/// Commit a fix in `workspace`, as a fix-first reviewer does, and return its
/// commit id.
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

/// A reviewer's committed fix must be in the caller's repository once
/// collection has run — and teardown must refuse to touch the workspace until
/// it is.
///
/// The second half is the ordering guarantee. `Preserve` before collection and
/// `Release` after is the same statement as "collection happens before
/// teardown", expressed as a property of the workspace rather than as a claim
/// about the order of two calls, so moving collection after teardown cannot
/// satisfy it.
#[test]
fn a_committed_fix_reaches_the_callers_repository_and_teardown_waits_for_it() {
    let root = TempDir::new().expect("tempdir");
    let caller = caller_repo(root.path());
    let branch = "ah-review-security-secrets-f5082bd8";
    let workspace = reviewer_workspace(root.path(), &caller, "security-secrets", branch);
    let fix = commit_fix(&workspace, "fix the secret leak");

    let reviewer = to_collect("security-secrets", &workspace, branch);

    assert!(
        !resolves(&caller, branch),
        "the fixture must start with the reviewer's branch absent from the caller"
    );
    assert!(
        !resolves(&caller, &fix),
        "the fixture must start with the reviewer's commit absent from the caller's object store"
    );
    let before = review_teardown_decision(&caller, &reviewer);
    assert!(
        matches!(before, ReviewTeardownDecision::Preserve { .. }),
        "an uncollected workspace must not be releasable, got {before:?}"
    );

    let report = collect_reviewer_branches(&caller, std::slice::from_ref(&reviewer));

    assert!(
        !report.failed(),
        "collection should have succeeded: {:?}",
        report.failures
    );
    assert_eq!(report.collected, vec!["security-secrets".to_string()]);
    assert!(
        resolves(&caller, branch),
        "the caller's repository must have {branch} after collection; without it the coordinator \
         merge dies on `fatal: bad revision` and teardown destroys the only copy"
    );
    assert_eq!(
        git(&caller, &["rev-parse", branch]),
        fix,
        "the reviewer's branch must point at its commit in the CALLER's repository"
    );
    assert!(
        git(&caller, &["log", "-1", "--format=%s", branch]).contains("fix the secret leak"),
        "the caller must hold the reviewer's commit itself, not just a ref"
    );
    assert_eq!(
        review_teardown_decision(&caller, &reviewer),
        ReviewTeardownDecision::Release,
        "once collected, the workspace holds nothing the caller lacks"
    );
}

/// A reviewer that found nothing to fix must still produce a branch, and that
/// branch must merge as a no-op.
///
/// The property is not "collect the reviewers that committed". A manifest that
/// lists only those makes "this reviewer found no defects" and "this reviewer's
/// fetch failed" the same observation, which is precisely how the original loss
/// stayed quiet. The second half of this cell pins the distinction: an
/// unreachable workspace produces a recorded failure and no branch, and the
/// two cases do not look alike.
#[test]
fn a_reviewer_that_committed_nothing_still_merges_as_a_no_op() {
    let root = TempDir::new().expect("tempdir");
    let caller = caller_repo(root.path());
    let base = git(&caller, &["rev-parse", "HEAD"]);
    let quiet_branch = "ah-review-idioms-0000aaaa";
    let quiet = reviewer_workspace(root.path(), &caller, "idioms", quiet_branch);

    // A workspace nobody has committed in is releasable even though the caller
    // has no branch for it: it holds the base commit and nothing else. A guard
    // that refused here would leak a ZFS clone and its origin snapshot for every
    // run that failed during preparation or was interrupted before any reviewer
    // wrote anything.
    let quiet_reviewer = to_collect("idioms", &quiet, quiet_branch);
    assert_eq!(
        review_teardown_decision(&caller, &quiet_reviewer),
        ReviewTeardownDecision::Release,
        "a workspace that holds no commit the caller lacks must stay reclaimable"
    );

    let lost_branch = "ah-review-security-injection-7a7d9073";
    let lost = ReviewerBranchToCollect {
        reviewer: "security-injection".to_string(),
        // A workspace that is already gone: what a destroyed clone looks like.
        exec_path: root.path().join("destroyed-clone"),
        task_branch: Some(lost_branch.to_string()),
    };

    let report = collect_reviewer_branches(&caller, &[quiet_reviewer, lost]);

    assert_eq!(
        report.collected,
        vec!["idioms".to_string()],
        "the reviewer that committed nothing must still be collected"
    );
    assert!(
        resolves(&caller, quiet_branch),
        "a reviewer that committed nothing must still leave a branch behind, or \"no fixes\" and \
         \"the fetch failed\" become the same observation"
    );
    assert_eq!(
        git(&caller, &["rev-parse", quiet_branch]),
        base,
        "a reviewer that committed nothing fetches its own base commit"
    );

    // …and that branch merges as a no-op rather than failing.
    let merge = Command::new("git")
        .arg("-C")
        .arg(&caller)
        .args([
            "merge",
            "--no-ff",
            "-m",
            "review: merge idioms",
            quiet_branch,
        ])
        .output()
        .expect("failed to run git merge");
    assert!(
        merge.status.success(),
        "merging a no-fix reviewer's branch must succeed: {}",
        String::from_utf8_lossy(&merge.stderr)
    );
    assert_eq!(
        git(&caller, &["rev-parse", "HEAD"]),
        base,
        "merging a no-fix reviewer's branch must change nothing"
    );

    // The failed fetch is a different observation, not an absent one.
    assert_eq!(
        report.failures.len(),
        1,
        "the unreachable reviewer must be recorded"
    );
    assert_eq!(report.failures[0].reviewer, "security-injection");
    assert!(
        !resolves(&caller, lost_branch),
        "a failed collection must not leave a branch that looks like a collected one"
    );
    let detail = report.failure_detail().expect("a failed collection has a detail");
    assert!(
        detail.contains("security-injection") && detail.contains("destroyed-clone"),
        "the failure must name the reviewer and the workspace holding the only copy: {detail}"
    );
}

/// One reviewer's collection failing must not cost the others theirs, and must
/// not be a warning in a log either: it has to reach the run's outcome.
///
/// The failing reviewer is listed **first**, so an implementation that aborts on
/// the first failure loses the second reviewer's fix and this cell says so.
#[test]
fn one_failed_collection_keeps_the_others_and_reaches_the_runs_outcome() {
    let root = TempDir::new().expect("tempdir");
    let caller = caller_repo(root.path());
    let good_branch = "ah-review-security-secrets-f5082bd8";
    let good = reviewer_workspace(root.path(), &caller, "security-secrets", good_branch);
    let fix = commit_fix(&good, "fix the secret leak");

    let doomed = ReviewerBranchToCollect {
        reviewer: "security-injection".to_string(),
        exec_path: root.path().join("destroyed-clone"),
        task_branch: Some("ah-review-security-injection-7a7d9073".to_string()),
    };

    let report = collect_reviewer_branches(
        &caller,
        &[doomed, to_collect("security-secrets", &good, good_branch)],
    );

    assert_eq!(
        report.collected,
        vec!["security-secrets".to_string()],
        "the reviewer after the failing one must still be collected"
    );
    assert!(
        resolves(&caller, good_branch),
        "the surviving reviewer's branch must exist in the caller's repository"
    );
    assert_eq!(
        git(&caller, &["rev-parse", good_branch]),
        fix,
        "the surviving reviewer's fix must be in the caller's repository"
    );
    assert!(
        report.failed(),
        "the failure must be recorded, not swallowed"
    );

    // And it must reach the run's terminal state, where a reader will see it.
    let run = FinishedRun::fan_out(
        "d4c9f1a2",
        "review",
        "reviewers",
        vec![
            WorkerVerdict::new("security-secrets", TerminalOutcome::Succeeded),
            WorkerVerdict::new("security-injection", TerminalOutcome::Succeeded),
        ],
        std::time::Duration::from_secs(120),
    )
    .with_run_steps(review_run_owned_steps(report.failed(), false, false));

    assert_eq!(
        run.outcome,
        TerminalOutcome::Failed,
        "a run that lost a reviewer's work has not succeeded, whatever its reviewers reported"
    );
    let summary = finished_summary(&run);
    assert!(
        summary.contains("collection failed"),
        "the summary must name the part that failed: {summary}"
    );
}

/// A run whose coordinator merge failed must not publish `succeeded`, and the
/// summary must say which part failed.
///
/// The observed event was
/// `"review ea83bfc1 succeeded: 2 reviewers, 2 passed, 0 failed after 31m56s"`
/// for a run whose merge died on `fatal: bad revision` and whose reviewer's fix
/// was destroyed. Every reviewer honestly reported `pass`: none of them could
/// know its commit never left its workspace.
#[test]
fn a_run_whose_merge_failed_does_not_report_succeeded() {
    let workers = vec![
        WorkerVerdict::new("security-secrets", TerminalOutcome::Succeeded),
        WorkerVerdict::new("security-injection", TerminalOutcome::Succeeded),
    ];
    let run = FinishedRun::fan_out(
        "ea83bfc1",
        "review",
        "reviewers",
        workers,
        std::time::Duration::from_secs(1916),
    )
    .with_run_steps(review_run_owned_steps(false, true, false));

    assert_eq!(
        run.outcome,
        TerminalOutcome::Failed,
        "the merge is part of the run's outcome, not a step after it"
    );
    let summary = finished_summary(&run);
    assert!(
        !summary.contains("succeeded"),
        "a run that lost its output must not say succeeded: {summary}"
    );
    assert!(
        summary.contains("merge failed"),
        "the summary must name the failing part: {summary}"
    );
    assert!(
        summary.contains("2 reviewers, 2 passed, 0 failed"),
        "the honest worker counts are still reported: {summary}"
    );

    // The same has to hold for the stored report, which is what
    // `ah session report` — the one command the event advertises — reads.
    let store = TempDir::new().expect("tempdir");
    let stored = finish_report(store.path(), &run, &std::collections::BTreeMap::new(), &[])
        .expect("store the report");
    let verdict = stored.verdict();
    assert!(
        verdict.contains("failed") && verdict.contains("merge failed"),
        "the stored verdict must state the failure and name the step: {verdict}"
    );
    assert!(
        stored.next_action().contains("merge step"),
        "a reader whose workers all passed must be pointed at the step that did not: {}",
        stored.next_action()
    );
}

/// `ah review cleanup` must refuse to release a workspace whose commits are not
/// in the caller's repository, and must still release the ones that are.
///
/// Driven through the real binary because the guard's value is where it is
/// *wired*: `review.rs` already forced `--keep-workspaces` on a merge failure,
/// commented "the unmerged reviewer commits would otherwise be unrecoverable",
/// and the ZFS clones were destroyed anyway. Releasing a workspace is
/// irreversible, so the decision belongs to the workspace's own state, and this
/// cell observes the actual `ah agent workspace cleanup` invocation rather than
/// an error string.
#[test]
fn cleanup_refuses_to_release_a_workspace_whose_commits_were_not_collected() {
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

    let report = collect_reviewer_branches(
        &caller,
        &[to_collect("security-secrets", &collected, collected_branch)],
    );
    assert!(!report.failed(), "the fixture's collection must succeed");

    let run_dir = caller.join("target").join("ah-review").join("cleanup-guard");
    std::fs::create_dir_all(run_dir.join("recording-daemon")).expect("create run dir");

    // The run's private `ah`, replaced by a recorder: every workspace release
    // goes through it, so its log is the ground truth about what was destroyed.
    let invocations = root.path().join("workspace-cleanup-invocations.log");
    let fake_ah = run_dir.join("recording-daemon").join("ah");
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

    let manifest = serde_json::json!([
        {
            "reviewer": "security-injection",
            "workspace": uncollected,
            "cleanupToken": "zfs:cow-v2:10:snapshot::clone-injection",
            "workingCopy": "cow-overlay",
            "provider": "zfs",
            "taskBranch": uncollected_branch,
            "baseCommit": git(&caller, &["rev-parse", "HEAD"]),
        },
        {
            "reviewer": "security-secrets",
            "workspace": collected,
            "cleanupToken": "zfs:cow-v2:10:snapshot::clone-secrets",
            "workingCopy": "cow-overlay",
            "provider": "zfs",
            "taskBranch": collected_branch,
            "baseCommit": git(&caller, &["rev-parse", "HEAD"]),
        }
    ]);
    std::fs::write(
        run_dir.join("parallel-reviewers.json"),
        serde_json::to_string_pretty(&manifest).expect("encode the manifest"),
    )
    .expect("write the manifest");

    let home = root.path().join("home");
    std::fs::create_dir_all(&home).expect("create a private HOME");
    let output = Command::new(ah_bin())
        .current_dir(&caller)
        .args(["review", "cleanup"])
        .arg(&run_dir)
        .env("HOME", &home)
        .env("AH_HOME", &home)
        .output()
        .expect("failed to run ah review cleanup");
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();

    assert!(
        !output.status.success(),
        "refusing to release a workspace is a failure the operator must see:\n{stdout}\n{stderr}"
    );
    assert!(
        stderr.contains("security-injection") || stdout.contains("security-injection"),
        "the refusal must name the reviewer whose work would be lost:\n{stdout}\n{stderr}"
    );

    let released = std::fs::read_to_string(&invocations).unwrap_or_default();
    assert!(
        released.contains("clone-secrets"),
        "the collected reviewer's workspace must still be released: {released:?}\n{stdout}\n{stderr}"
    );
    assert!(
        !released.contains("clone-injection"),
        "the uncollected reviewer's workspace must NOT be released: {released:?}"
    );
    assert!(
        uncollected.join(".git").exists(),
        "the preserved workspace must still be on disk"
    );
}
