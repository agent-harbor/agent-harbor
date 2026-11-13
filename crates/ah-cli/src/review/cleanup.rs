// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![allow(clippy::disallowed_methods)] // the review commands narrate themselves on stdout

//! `ah review cleanup <RUN_DIR>` and `ah review cleanup-orphans` — releasing a
//! run's reviewer workspaces and per-reviewer branches, under the lifetime rule
//! (a live run's workspaces are its own) and the content invariant (a workspace
//! holding a commit the caller lacks is never released).
//!
//! The review loop tears its run down through this command; an operator runs it
//! after a run that kept its workspaces for a human.

use super::{ReviewCleanupArgs, ReviewCleanupOrphansArgs};
use ah_mux_core::Multiplexer;
use ah_process_output::ReliableOutput;
use anyhow::Context as _;
use serde::Deserialize;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::process::Command;

use ah_rest_api_contract::SessionStatus;

use super::invocation::*;
use super::merge::*;
use super::subject::*;

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewWorkspaceCleanupTarget {
    /// The reviewer the workspace was allocated for.
    pub reviewer: String,
    /// The daemon session the reviewer ran as. Before its workspace is
    /// released the session is stopped through the daemon and confirmed
    /// terminal (`stop_reviewer_sessions`), because the run's owner dying does
    /// not stop it: reviewers are daemon sessions, not children of the run.
    /// Optional for manifests written before reviewers were daemon sessions.
    #[serde(default)]
    pub session_id: Option<String>,
    /// Where the workspace was prepared.
    #[serde(alias = "workspace")]
    pub exec_path: PathBuf,
    /// The provider token that releases it, when a provider allocated it.
    pub cleanup_token: Option<String>,
    /// The git branch the reviewer works on inside it.
    pub task_branch: Option<String>,
    /// Snapshot HEAD recorded at workspace-prepare time. Optional for
    /// backward compatibility with manifests written before Issue C.
    #[serde(default)]
    pub base_commit: Option<String>,
    /// Where the review loop records this reviewer's exit status once its
    /// session has ended (`writeStatusFile` in
    /// `ah-lib/loops/review-fan-out.ts`). Its existence is the run's own
    /// statement that this sub-session has stopped, which is what
    /// [`review_run_lifetime`] reads to word its refusal. Optional because
    /// manifests written before the lifetime rule do not carry it; the path is
    /// then derived from the run directory, which is where every run has always
    /// put it.
    #[serde(default)]
    pub status_file: Option<PathBuf>,
    /// Where the reviewer wrote its report, for the conflict resolver's view of
    /// its side. Optional for manifests written before the loop recorded it.
    #[serde(default)]
    pub report_file: Option<PathBuf>,
    /// The loop's verdict for this reviewer (`succeeded`, `failed`,
    /// `cancelled`), derived from structured facts, for the conflict
    /// resolver's view of its side. Absent: the reviewer never reached one.
    #[serde(default)]
    pub verdict: Option<String>,
}

/// One reviewer's collectable work: the workspace it ran in, and the branch its
/// commits have to arrive on in the caller's repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewerBranchToCollect {
    /// The reviewer's role name, for the failure an operator reads.
    pub reviewer: String,
    /// Where the reviewer actually worked. May be a separate git object store.
    pub exec_path: PathBuf,
    /// The branch the reviewer committed on, or `None` for an execution mode
    /// that never had one of its own (in-place, remote sandbox).
    pub task_branch: Option<String>,
}

impl ReviewerBranchToCollect {
    /// The branch to collect onto, or `None` when this reviewer has nothing
    /// branch-shaped to collect.
    fn collectable_branch(&self) -> Option<&str> {
        self.task_branch.as_deref().map(str::trim).filter(|branch| !branch.is_empty())
    }
}

/// Whether two paths are the same checkout. Compared through `canonicalize` so
/// a symlinked or `..`-bearing path is not mistaken for a separate workspace,
/// falling back to path equality when either path cannot be resolved.
pub(crate) fn same_git_checkout(left: &Path, right: &Path) -> bool {
    match (left.canonicalize(), right.canonicalize()) {
        (Ok(left), Ok(right)) => left == right,
        _ => left == right,
    }
}

impl From<&ReviewWorkspaceCleanupTarget> for ReviewerBranchToCollect {
    fn from(target: &ReviewWorkspaceCleanupTarget) -> Self {
        Self {
            reviewer: target.reviewer.clone(),
            exec_path: target.exec_path.clone(),
            task_branch: target.task_branch.clone(),
        }
    }
}

/// What teardown may do with one reviewer workspace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReviewTeardownDecision {
    /// The caller's repository already has everything this workspace holds, so
    /// releasing it loses nothing.
    Release,
    /// Releasing it now would destroy commits that exist nowhere else.
    Preserve {
        /// What would be lost, and how to collect it by hand.
        reason: String,
    },
}

/// Decide whether one reviewer's workspace may be destroyed.
///
/// Stated as an **invariant on the workspace** rather than as a flag set when
/// some other step failed. The Rust loop body this replaced already forced
/// `--keep-workspaces` when the coordinator merge failed, commented "the
/// unmerged reviewer commits would otherwise be unrecoverable"; the ZFS clones
/// were destroyed anyway, and keying teardown on "did a later step fail?" is
/// why. The only question that decides whether releasing a workspace loses work
/// is whether the caller's repository already holds what that workspace holds.
///
/// Phrased this way it also pins the ordering the review loop's collection
/// step (`collectBranches` in `ah-lib/loops/review-isolation.ts`) depends on:
/// if collection were ever moved after teardown, every reviewer
/// that committed would take the `Preserve` branch and the run would say so,
/// instead of quietly destroying the commits.
#[must_use]
pub fn review_teardown_decision(
    repo_root: &Path,
    reviewer: &ReviewerBranchToCollect,
) -> ReviewTeardownDecision {
    let Some(branch) = reviewer.collectable_branch() else {
        // No branch of its own: in-place or a remote sandbox. Nothing here is
        // this workspace's only copy.
        return ReviewTeardownDecision::Release;
    };
    if same_git_checkout(repo_root, &reviewer.exec_path) {
        return ReviewTeardownDecision::Release;
    }
    let Some(workspace_head) = read_workspace_head(&reviewer.exec_path) else {
        // Unreadable: either already released or never a checkout. There is
        // nothing left to preserve, and refusing forever would leak the
        // substrate resources this path exists to reclaim.
        return ReviewTeardownDecision::Release;
    };
    // The question is whether this repository would lose a commit, so it is
    // asked of the commit and not of the ref. A workspace that was prepared and
    // never committed in — a run that failed during preparation, or was
    // interrupted before any reviewer wrote anything — sits at the base commit
    // the caller already has, and refusing to reclaim it would leak a ZFS clone
    // and its origin snapshot for no work at all.
    if repository_has_commit(repo_root, &workspace_head) {
        return ReviewTeardownDecision::Release;
    }
    ReviewTeardownDecision::Preserve {
        reason: format!(
            "{workspace_head} in {} is not in this repository, so releasing the workspace would \
             destroy it; collect it with \
             `git fetch --no-tags --force {} HEAD:refs/heads/{branch}` before cleaning up",
            reviewer.exec_path.display(),
            reviewer.exec_path.display(),
        ),
    }
}

/// Whether `repo_root`'s object store holds `commit`.
///
/// `git rev-parse --verify` is not enough: handed a full 40-hex id it echoes it
/// back without checking that the repository has the object, so the peeled
/// `^{commit}` form is what actually answers the question.
pub(crate) fn repository_has_commit(repo_root: &Path, commit: &str) -> bool {
    std::process::Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["cat-file", "-e"])
        .arg(format!("{commit}^{{commit}}"))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

/// Whether the process that owns `run_dir` is still running.
///
/// False for a run directory with no marker (every run written before the
/// lifetime rule, and every run that has finished), and false for a marker whose
/// pid is gone or has been recycled into a different process. Both defaults are
/// "not live" on purpose: the failure mode of guessing "live" is a workspace
/// nothing ever reclaims.
///
/// A marker file in the run directory rather than the run's session row: the
/// question is "is the OS process that owns these workspaces still alive",
/// which a row that says `running` until somebody updates it cannot answer.
/// The marker, its writer and its reader are [`crate::detach`]'s, shared by
/// every launching command.
pub(crate) fn review_run_owner_is_alive(run_dir: &Path) -> bool {
    crate::detach::owner_marker_names_a_live_process(run_dir)
}

/// One reviewer's sub-session, as far as the lifetime rule is concerned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewerSubSession {
    /// The reviewer's role name, for the message an operator reads.
    pub reviewer: String,
    /// The file the review loop writes the reviewer's exit status into once
    /// its session has ended. Its presence means the sub-session has stopped.
    pub status_file: PathBuf,
}

/// Whether a review run's resources are still the reviewers' or already the
/// run's to release.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReviewRunLifetime {
    /// The run is over, so it no longer holds its workspaces. Its reviewer
    /// *sessions* may still be running — they are daemon sessions, and a run
    /// whose owner was killed (SIGKILL, a crash) never cancelled them — so a
    /// workspace is released only once its session is confirmed stopped
    /// ([`stop_reviewer_sessions`]), and then only subject to
    /// [`review_teardown_decision`], which is a separate question.
    Finished,
    /// The run is still going, so every workspace in it is in use. Releasing
    /// *any* of them is refused, including one whose own reviewer stopped an
    /// hour ago: the run still owns them, and a reviewer that has not committed
    /// yet has no other copy of its work.
    Running {
        /// The reviewers that have not recorded an exit status yet. May be empty
        /// when every reviewer has stopped but the run has not finished its own
        /// steps (collection, the coordinator merge) — the workspaces are the
        /// run's until it does.
        reviewers_still_going: Vec<String>,
    },
}

impl ReviewRunLifetime {
    /// What to tell an operator whose cleanup was refused.
    fn refusal(&self, run_dir: &Path) -> String {
        let Self::Running {
            reviewers_still_going,
        } = self
        else {
            return String::new();
        };
        let waiting = if reviewers_still_going.is_empty() {
            "its reviewers have all stopped but the run has not finished".to_string()
        } else {
            format!("still running: {}", reviewers_still_going.join(", "))
        };
        format!(
            "review run {} is still going ({waiting}); its reviewers' workspaces belong to that \
             run until it finishes. Let it finish, or interrupt it, and it will release them \
             itself; `ah review cleanup {}` reclaims whatever is left afterwards",
            run_dir.display(),
            run_dir.display(),
        )
    }
}

/// Decide whether `run_dir`'s reviewer workspaces may be released yet.
///
/// Asked of the run, never of one reviewer, because the resource being protected
/// is not only the workspace of the reviewer that is still going: releasing a
/// finished reviewer's clone tears down substrate its live peers may share (a
/// ZFS clone's origin snapshot) and deletes the branch the coordinator merge has
/// not run yet. So one live reviewer holds the whole run's resources.
///
/// The owner marker is the authority and the status files only refine the
/// message, which is what keeps this rule from becoming a leak: a run whose
/// process is gone is finished, whatever its reviewers managed to record.
///
/// "Finished" is a statement about the run, not about its reviewers: the loop
/// cancels its reviewer sessions on SIGINT, SIGTERM and SIGHUP, but an owner
/// that was SIGKILLed or crashed leaves them running under the daemon. The
/// release path therefore stops each reviewer's session itself before it
/// touches the workspace ([`stop_reviewer_sessions`]).
#[must_use]
pub fn review_run_lifetime(run_dir: &Path, reviewers: &[ReviewerSubSession]) -> ReviewRunLifetime {
    if !review_run_owner_is_alive(run_dir) {
        return ReviewRunLifetime::Finished;
    }
    ReviewRunLifetime::Running {
        reviewers_still_going: reviewers
            .iter()
            .filter(|reviewer| !reviewer.status_file.exists())
            .map(|reviewer| reviewer.reviewer.clone())
            .collect(),
    }
}

/// Where a run records one reviewer's exit status. Mirrors the review loop's
/// `buildPlans` (`ah-lib/loops/review-fan-out.ts`), so a manifest that predates
/// `statusFile` still resolves to the file its run has been writing all along.
pub(crate) fn review_reviewer_status_file(run_dir: &Path, reviewer: &str) -> PathBuf {
    run_dir.join(format!("ah-review-{reviewer}.status"))
}

pub(crate) fn review_sub_sessions(
    run_dir: &Path,
    targets: &[ReviewWorkspaceCleanupTarget],
) -> Vec<ReviewerSubSession> {
    targets
        .iter()
        .map(|target| ReviewerSubSession {
            reviewer: target.reviewer.clone(),
            status_file: target
                .status_file
                .clone()
                .unwrap_or_else(|| review_reviewer_status_file(run_dir, &target.reviewer)),
        })
        .collect()
}

/// The run manifest `ah review merge`, `cleanup` and `cleanup-orphans` read.
pub(crate) fn read_review_manifest(
    run_dir: &Path,
) -> anyhow::Result<Vec<ReviewWorkspaceCleanupTarget>> {
    let manifest_path = run_dir.join("parallel-reviewers.json");
    let content = fs::read_to_string(&manifest_path)
        .with_context(|| format!("failed to read review manifest {}", manifest_path.display()))?;
    serde_json::from_str(&content).with_context(|| {
        format!(
            "failed to parse review manifest {}",
            manifest_path.display()
        )
    })
}

pub(crate) async fn cleanup_review_run(
    args: ReviewCleanupArgs,
    config: &crate::config::Config,
) -> anyhow::Result<()> {
    let repo_root = git_repo_root()?;
    let manifest_path = args.run_dir.join("parallel-reviewers.json");
    let content = fs::read_to_string(&manifest_path)
        .with_context(|| format!("failed to read review manifest {}", manifest_path.display()))?;
    let targets: Vec<ReviewWorkspaceCleanupTarget> =
        serde_json::from_str(&content).with_context(|| {
            format!(
                "failed to parse review manifest {}",
                manifest_path.display()
            )
        })?;

    let lifetime =
        review_run_lifetime(&args.run_dir, &review_sub_sessions(&args.run_dir, &targets));
    cleanup_review_run_resources(
        &targets,
        &repo_root,
        &args.run_dir,
        &lifetime,
        &ReviewerSessions::discover(config),
        false,
        args.dry_run,
    )
    .await
}

/// Sweep abandoned reviewer worktrees and branches from previous review runs.
///
/// This runs a two-phase sweep:
///
/// 1. For every direct child of `--root` that holds a `parallel-reviewers.json`
///    manifest, call the same cleanup path as `ah review cleanup <RUN_DIR>`.
///    Errors from individual manifests are collected and reported but do not
///    abort the sweep — a single broken manifest must not block cleanup of
///    every other orphan.
/// 2. Re-scan `git worktree list` for any worktree whose branch is prefixed
///    with `ah-review-` and is NOT referenced by any manifest we just
///    processed. These are runs whose manifest is missing, was never written,
///    or whose `ah agent workspace cleanup` failed in phase 1 (for example
///    because the original snapshot daemon is no longer reachable). For each
///    such worktree we force-remove the worktree and delete the branch.
///
/// The two-phase design exists because the manifest-driven path is the
/// canonical cleanup contract (it knows the snapshot provider, cleanup token,
/// and the exact filesystem layout), but historically — and any time an
/// `ah review` run is killed before it writes `parallel-reviewers.json` —
/// worktrees and branches survive on disk without a manifest. Phase 2 is the
/// belt-and-braces sweep for those orphans; it intentionally only touches
/// worktrees whose branch starts with `ah-review-` so it never disturbs
/// unrelated checkouts.
pub(crate) async fn cleanup_review_orphans(
    args: ReviewCleanupOrphansArgs,
    config: &crate::config::Config,
) -> anyhow::Result<()> {
    let repo_root = git_repo_root()?;
    let root = args.root.unwrap_or_else(|| repo_root.join("target").join("ah-review"));
    let sessions = ReviewerSessions::discover(config);
    cleanup_review_orphans_with_root(&root, &repo_root, &sessions, args.dry_run).await
}

pub(crate) async fn cleanup_review_orphans_with_root(
    root: &Path,
    repo_root: &Path,
    sessions: &ReviewerSessions,
    dry_run: bool,
) -> anyhow::Result<()> {
    if !root.exists() {
        println!(
            "No review root to sweep: {} does not exist.",
            root.display()
        );
        return Ok(());
    }

    println!(
        "Sweeping orphan reviewer workspaces under {}{}",
        root.display(),
        if dry_run { " (dry-run)" } else { "" }
    );

    // Phase 1: process every manifest under `root`.
    //
    // `manifest_errors` collects hard manifest-level failures (unreadable
    // file, invalid JSON). Those are always surfaced because the user needs
    // to know their manifest is corrupted — phase 2 cannot recover the
    // information that was lost.
    //
    // `cleanup_errors` collects downstream failures from
    // `cleanup_review_run_resources` (e.g. `git branch -D` rejecting a
    // checked-out branch). These are commonly recovered by phase 2, so we
    // do not bail on them when the post-sweep state ends up clean.
    let mut manifest_errors: Vec<String> = Vec::new();
    let mut cleanup_errors: Vec<String> = Vec::new();
    // Workspaces kept because their reviewer's session could not be confirmed
    // stopped. Always surfaced: the caller asked for them to be released.
    let mut session_refusals: Vec<String> = Vec::new();
    // Run directories whose run is still going, collected so phase 2 can be
    // skipped: it force-deletes every `ah-review-*` worktree and branch it can
    // see, and it cannot tell which run they belong to.
    let mut live_runs: Vec<PathBuf> = Vec::new();

    let entries = fs::read_dir(root)
        .with_context(|| format!("failed to list review root {}", root.display()))?;
    let mut run_dirs: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| {
            let path = entry.path();
            if path.is_dir() && path.join("parallel-reviewers.json").is_file() {
                Some(path)
            } else {
                None
            }
        })
        .collect();
    run_dirs.sort();

    for run_dir in &run_dirs {
        let manifest_path = run_dir.join("parallel-reviewers.json");
        let content = match fs::read_to_string(&manifest_path) {
            Ok(content) => content,
            Err(err) => {
                manifest_errors.push(format!("failed to read {}: {err}", manifest_path.display()));
                continue;
            }
        };
        let targets: Vec<ReviewWorkspaceCleanupTarget> = match serde_json::from_str(&content) {
            Ok(targets) => targets,
            Err(err) => {
                manifest_errors.push(format!(
                    "failed to parse {}: {err}",
                    manifest_path.display()
                ));
                continue;
            }
        };

        // A run that is still going is not an orphan. Skipping it is not an
        // error, and it is not optional either: this sweep used to tear down the
        // ZFS clones of a review that was still running, because a live run's
        // manifest looks exactly like a dead one's.
        let lifetime = review_run_lifetime(run_dir, &review_sub_sessions(run_dir, &targets));
        if matches!(lifetime, ReviewRunLifetime::Running { .. }) {
            println!(
                "Skipping {}: {}",
                manifest_path.display(),
                lifetime.refusal(run_dir)
            );
            live_runs.push(run_dir.clone());
            continue;
        }

        println!(
            "Cleaning manifest {} ({} target(s))",
            manifest_path.display(),
            targets.len()
        );
        if let Err(err) = cleanup_review_run_resources(
            &targets, repo_root, run_dir, &lifetime, sessions, false, dry_run,
        )
        .await
        {
            // A reviewer still running holds its run's worktrees exactly as a
            // live owner does, so phase 2 must not sweep them either.
            // And unlike a cleanup error, no later phase recovers it.
            if err.downcast_ref::<ReviewerSessionsNotStopped>().is_some() {
                live_runs.push(run_dir.clone());
                session_refusals.push(format!("{}: {err:#}", manifest_path.display()));
            } else {
                cleanup_errors.push(format!("{}: {err:#}", manifest_path.display()));
            }
        }
    }

    // Phase 2: belt-and-braces sweep of every `ah-review-*` worktree AND
    // bare branch still on disk. After phase 1 ran the manifest-driven
    // cleanup for every manifest under `root`, anything still bearing the
    // `ah-review-` prefix is either: (a) a manifest target whose phase-1
    // teardown failed (e.g. snapshot daemon unreachable), (b) a worktree
    // whose manifest was never written or has since been deleted, or (c)
    // a branch left dangling by a prior cleanup that removed the worktree
    // but failed to delete the branch. All three are orphans for our
    // purposes; the sweep removes them with `git worktree remove --force`
    // followed by `git branch -D`. See the comment above
    // `cleanup_review_orphans` for the rationale.
    //
    // It is skipped entirely while any run under `root` is still going. Phase 2
    // matches on the `ah-review-` prefix alone, so it cannot tell a dead run's
    // leftovers from the worktree a live reviewer is working in, nor from the
    // branch a live run has just collected — and it removes both with
    // `--force`. A sweep that cannot distinguish them must not run.
    let worktrees = if live_runs.is_empty() {
        list_review_orphan_worktrees(repo_root).await?
    } else {
        println!(
            "Skipping the phase-2 `ah-review-*` sweep: {} run(s) under {} are still going, and \
             the sweep cannot tell their worktrees and branches from an orphan's.",
            live_runs.len(),
            root.display()
        );
        Vec::new()
    };

    let mut phase2_errors: Vec<String> = Vec::new();
    for entry in &worktrees {
        if dry_run {
            println!(
                "Would remove orphan reviewer worktree {} (branch {})",
                entry.path.display(),
                entry.branch
            );
            continue;
        }
        println!(
            "Removing orphan reviewer worktree {} (branch {})",
            entry.path.display(),
            entry.branch
        );
        if let Err(err) = remove_review_worktree_and_branch(repo_root, entry).await {
            phase2_errors.push(format!("{}: {err:#}", entry.path.display()));
        }
    }

    // Bare-branch sweep: branches with the `ah-review-` prefix whose worktree
    // is already gone (or never existed). These accumulate when a prior run's
    // worktree-remove succeeded but the branch-delete failed, or when a phase
    // 1 cleanup left behind a stranded branch.
    let bare_branches = if live_runs.is_empty() {
        list_review_orphan_bare_branches(repo_root).await?
    } else {
        Vec::new()
    };
    for branch in &bare_branches {
        if dry_run {
            println!("Would delete bare orphan review branch {branch}");
            continue;
        }
        println!("Deleting bare orphan review branch {branch}");
        if let Err(err) = delete_review_branch(repo_root, branch).await {
            phase2_errors.push(format!("branch {branch}: {err:#}"));
        }
    }

    if dry_run {
        // No actual mutations to verify; phase-1/phase-2 errors at this
        // point would all be "would-fail" projections that haven't been
        // re-validated. Surface unreadable/unparsable manifests but stay
        // quiet about would-be cleanup errors.
        if !manifest_errors.is_empty() {
            anyhow::bail!(
                "review orphan dry-run surfaced {} manifest issue(s):\n{}",
                manifest_errors.len(),
                manifest_errors.join("\n")
            );
        }
        println!(
            "Orphan sweep dry-run finished. Saw {} manifest(s); {} phase-2 worktree(s).",
            run_dirs.len(),
            worktrees.len()
        );
        return Ok(());
    }

    // Recompute the post-sweep state. Cleanup errors in phase 1 commonly
    // resolve themselves once phase 2 runs (e.g. `git branch -D` rejecting a
    // branch that is still checked out in a worktree that phase 2 removes).
    // We always surface manifest-level errors (unreadable/unparsable JSON)
    // because no later phase can recover them.
    let (residual_worktrees, residual_branches) = if live_runs.is_empty() {
        (
            list_review_orphan_worktrees(repo_root).await?,
            list_review_branches(repo_root).await?,
        )
    } else {
        // Nothing was swept, so nothing is residue: the worktrees and branches
        // still on disk belong to a run that is using them.
        (Vec::new(), Vec::new())
    };

    let has_residue = !residual_worktrees.is_empty() || !residual_branches.is_empty();
    if !manifest_errors.is_empty() || has_residue || !session_refusals.is_empty() {
        let mut combined = manifest_errors;
        combined.extend(session_refusals);
        if has_residue {
            combined.extend(cleanup_errors);
            combined.extend(phase2_errors);
            for entry in &residual_worktrees {
                combined.push(format!(
                    "residual worktree: {} (branch {})",
                    entry.path.display(),
                    entry.branch
                ));
            }
            for branch in &residual_branches {
                combined.push(format!("residual branch: {branch}"));
            }
        }
        anyhow::bail!(
            "review orphan cleanup completed with {} issue(s):\n{}",
            combined.len(),
            combined.join("\n")
        );
    }

    println!(
        "Orphan sweep finished. Processed {} manifest(s); removed {} worktree(s) in phase 2.",
        run_dirs.len(),
        worktrees.len()
    );
    if !cleanup_errors.is_empty() || !phase2_errors.is_empty() {
        println!(
            "Note: {} non-fatal cleanup error(s) and {} phase-2 error(s) were recovered.",
            cleanup_errors.len(),
            phase2_errors.len()
        );
    }
    Ok(())
}

/// List branches prefixed with `ah-review-` that are NOT currently checked
/// out in any worktree. After phase 2 has removed the orphan worktrees, any
/// such surviving branches are bare leftovers from an earlier failed cleanup.
pub(crate) async fn list_review_orphan_bare_branches(
    repo_root: &Path,
) -> anyhow::Result<Vec<String>> {
    let worktree_output = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["worktree", "list", "--porcelain"])
        .output()
        .await
        .context("failed to run git worktree list --porcelain")?;
    if !worktree_output.status.success() {
        anyhow::bail!(
            "git worktree list failed: {}",
            String::from_utf8_lossy(&worktree_output.stderr).trim()
        );
    }
    let mut active_branches: BTreeSet<String> = BTreeSet::new();
    for line in String::from_utf8_lossy(&worktree_output.stdout).lines() {
        if let Some(rest) = line.strip_prefix("branch ") {
            active_branches.insert(rest.trim_start_matches("refs/heads/").to_string());
        }
    }

    let branches = list_review_branches(repo_root).await?;
    Ok(branches
        .into_iter()
        .filter(|branch| !active_branches.contains(branch))
        .collect())
}

pub(crate) async fn delete_review_branch(repo_root: &Path, branch: &str) -> anyhow::Result<()> {
    let exists = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["show-ref", "--verify", "--quiet"])
        .arg(format!("refs/heads/{branch}"))
        .status()
        .await
        .with_context(|| format!("failed to check review branch {branch}"))?;
    if !exists.success() {
        return Ok(());
    }
    let output = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["branch", "-D", branch])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .await
        .with_context(|| format!("failed to delete review branch {branch}"))?;
    if !output.status.success() {
        anyhow::bail!(
            "git branch -D failed for {branch}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

pub(crate) async fn list_review_branches(repo_root: &Path) -> anyhow::Result<Vec<String>> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["branch", "--format=%(refname:short)"])
        .output()
        .await
        .context("failed to list git branches")?;
    if !output.status.success() {
        anyhow::bail!(
            "git branch failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(|line| line.trim().to_string())
        .filter(|line| line.starts_with("ah-review-"))
        .collect())
}

#[derive(Clone, Debug)]
pub(crate) struct ReviewOrphanWorktree {
    path: PathBuf,
    branch: String,
}

/// List every git worktree whose branch starts with `ah-review-`. Used by
/// phase 2 of the orphan sweep — after phase 1 has driven the per-manifest
/// cleanup, anything still listed here is an orphan to be torn down. The
/// function intentionally has no filter parameter: phase 2 must catch
/// worktrees whose manifest is missing as well as worktrees whose manifest
/// just failed phase-1 teardown.
pub(crate) async fn list_review_orphan_worktrees(
    repo_root: &Path,
) -> anyhow::Result<Vec<ReviewOrphanWorktree>> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["worktree", "list", "--porcelain"])
        .output()
        .await
        .context("failed to run git worktree list --porcelain")?;
    if !output.status.success() {
        anyhow::bail!(
            "git worktree list failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut current_path: Option<PathBuf> = None;
    let mut current_branch: Option<String> = None;
    let mut orphans = Vec::new();

    let mut commit_entry = |path: &mut Option<PathBuf>, branch: &mut Option<String>| {
        if let (Some(path), Some(branch)) = (path.take(), branch.take()) {
            if branch.starts_with("ah-review-") {
                orphans.push(ReviewOrphanWorktree { path, branch });
            }
        } else {
            // Entries without a branch (detached HEAD) are ignored.
            *path = None;
            *branch = None;
        }
    };

    for line in stdout.lines() {
        if let Some(rest) = line.strip_prefix("worktree ") {
            commit_entry(&mut current_path, &mut current_branch);
            current_path = Some(PathBuf::from(rest));
        } else if let Some(rest) = line.strip_prefix("branch ") {
            current_branch = Some(rest.trim_start_matches("refs/heads/").to_string());
        } else if line.is_empty() {
            commit_entry(&mut current_path, &mut current_branch);
        }
    }
    commit_entry(&mut current_path, &mut current_branch);

    Ok(orphans)
}

pub(crate) async fn remove_review_worktree_and_branch(
    repo_root: &Path,
    entry: &ReviewOrphanWorktree,
) -> anyhow::Result<()> {
    let remove = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["worktree", "remove", "--force"])
        .arg(&entry.path)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .await
        .with_context(|| {
            format!(
                "failed to run git worktree remove for {}",
                entry.path.display()
            )
        })?;
    if !remove.status.success() {
        let stderr = String::from_utf8_lossy(&remove.stderr);
        // If git no longer recognises the worktree, fall through to branch
        // deletion — the worktree directory may already be gone.
        if !stderr.contains("is not a working tree") && !stderr.contains("No such file") {
            anyhow::bail!(
                "git worktree remove failed for {}: {}",
                entry.path.display(),
                stderr.trim()
            );
        }
    }

    let exists = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["show-ref", "--verify", "--quiet"])
        .arg(format!("refs/heads/{}", entry.branch))
        .status()
        .await
        .with_context(|| format!("failed to check review branch {}", entry.branch))?;
    if !exists.success() {
        return Ok(());
    }

    let delete = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["branch", "-D", &entry.branch])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .await
        .with_context(|| format!("failed to delete review branch {}", entry.branch))?;
    if !delete.status.success() {
        anyhow::bail!(
            "git branch -D failed for {}: {}",
            entry.branch,
            String::from_utf8_lossy(&delete.stderr).trim()
        );
    }
    Ok(())
}

/// Release one review run's resources: stop the reviewers' sessions, close
/// their panes, then release their workspaces — in that order.
///
/// `lifetime` is how the caller knows it is allowed to do this at all. The run
/// itself passes [`ReviewRunLifetime::Finished`] because its reviewer phase has
/// returned; `ah review cleanup` and `ah review cleanup-orphans` have to *ask*
/// with [`review_run_lifetime`], because the run they are pointed at may still
/// be going — and until this gate existed, `cleanup-orphans` would happily
/// destroy a live run's ZFS clones out from under its reviewers.
///
/// `sessions` is where the reviewers' daemon sessions are stopped
/// ([`ReviewerSessions::discover`] in production). If any reviewer's session
/// cannot be confirmed stopped, nothing of the run is released and the call
/// fails with a [`ReviewerSessionsNotStopped`] naming it.
pub async fn cleanup_review_run_resources(
    targets: &[ReviewWorkspaceCleanupTarget],
    repo_root: &Path,
    run_dir: &Path,
    lifetime: &ReviewRunLifetime,
    sessions: &ReviewerSessions,
    keep_workspaces: bool,
    dry_run: bool,
) -> anyhow::Result<()> {
    if keep_workspaces {
        println!(
            "Keeping reviewer workspaces and multiplexer windows because --keep-workspaces is set."
        );
        // Not returning early is the whole point: "keep" has to be *done*, not
        // merely not-undone. A provider-allocated workspace is kept alive by a
        // detached owner-liveness worker bound to the process that provisioned
        // it, and that worker destroys the workspace once its owner exits — it
        // never sees this flag. Declining to tear the workspaces down here is
        // exactly the sequence that destroyed a reviewer's security fix on a
        // real ZFS run.
        preserve_review_workspaces_past_this_process(targets, dry_run).await;
        return Ok(());
    }

    // The lifetime rule, checked before anything is touched: a sub-session's
    // resources belong to the run, so a run that is still going keeps all of
    // them. Refused rather than skipped, because the caller asked for a
    // teardown and did not get one.
    if matches!(lifetime, ReviewRunLifetime::Running { .. }) {
        let refusal = lifetime.refusal(run_dir);
        if dry_run {
            println!(
                "Would KEEP every workspace of {}: {refusal}",
                run_dir.display()
            );
            return Ok(());
        }
        anyhow::bail!("{refusal}");
    }

    // Stopping the reviewers comes FIRST, and is not cosmetics: a run whose
    // owner was killed leaves its reviewer sessions running under the daemon,
    // and releasing a workspace under a live agent destroys whatever it had not
    // committed. Each reviewer's session is cancelled through the daemon and
    // confirmed terminal.
    let not_stopped = stop_reviewer_sessions(
        targets,
        sessions,
        REVIEWER_SESSION_STOP_WAIT,
        REVIEWER_SESSION_STOP_POLL,
        dry_run,
    )
    .await;
    // One reviewer that may still be running holds the whole run's resources,
    // for the reason `review_run_lifetime` gives: a finished peer's clone can
    // share substrate with it (a ZFS clone's origin snapshot). So nothing is
    // released, and the caller is told which sessions to stop.
    if !not_stopped.is_empty() {
        let mut lines = vec![format!(
            "kept every workspace of {}: a reviewer may still be running in one of them",
            run_dir.display()
        )];
        lines.extend(not_stopped.iter().map(|(reviewer, why)| format!("{reviewer}: {why}")));
        return Err(ReviewerSessionsNotStopped {
            message: lines.join("\n"),
        }
        .into());
    }

    // The panes only *watch* the reviewers (`ah session watch`), so closing
    // them is cosmetic. A `?` here used to skip workspace cleanup entirely
    // whenever the tmux step failed, trading a leaked window for leaked disk.
    // Run both, and report the window failure only if the workspaces released
    // cleanly.
    let windows = close_review_windows(run_dir, dry_run).await;
    let workspaces = match workspace_releaser() {
        Ok(ah) => cleanup_review_workspaces(targets, repo_root, &ah, false, dry_run).await,
        Err(error) => Err(error.context("resolve this ah executable for the workspace cleanup")),
    };
    match (windows, workspaces) {
        (Ok(()), workspaces) => workspaces,
        (Err(window_error), Ok(())) => Err(window_error),
        (Err(window_error), Err(workspace_error)) => {
            tracing::warn!("failed to close review multiplexer windows: {window_error:#}");
            Err(workspace_error)
        }
    }
}

/// How long the release path waits for a cancelled reviewer session to reach a
/// terminal status before it keeps that reviewer's workspace instead.
pub const REVIEWER_SESSION_STOP_WAIT: Duration = Duration::from_secs(60);

/// How often a cancelled reviewer session's status is re-read.
const REVIEWER_SESSION_STOP_POLL: Duration = Duration::from_millis(500);

/// The release path refused at least one reviewer's workspace because its
/// session could not be confirmed stopped. Distinct from other cleanup failures
/// because it means the run is, in effect, still live: the orphan sweep must not
/// force-remove that run's `ah-review-*` worktrees in its prefix-matching phase.
#[derive(Debug)]
pub struct ReviewerSessionsNotStopped {
    message: String,
}

impl std::fmt::Display for ReviewerSessionsNotStopped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ReviewerSessionsNotStopped {}

/// What the release path needs from the daemon that ran a run's reviewers.
#[async_trait::async_trait]
pub trait ReviewerSessionControl: Send + Sync {
    /// The session's status; `Ok(None)` when the daemon has no such session.
    async fn status(&self, session_id: &str) -> anyhow::Result<Option<SessionStatus>>;
    /// Ask the daemon to cancel (force-terminate) the session.
    async fn cancel(&self, session_id: &str) -> anyhow::Result<()>;
}

/// Where a run's reviewer sessions are asked about and stopped.
pub enum ReviewerSessions {
    /// No daemon is running on this host, so no session of it is either.
    NoDaemon,
    /// The daemon that runs them.
    Daemon(Box<dyn ReviewerSessionControl>),
    /// A daemon may be running and could not be reached; why. Every reviewer
    /// with a session keeps its workspace.
    Unreachable(String),
}

impl ReviewerSessions {
    /// The daemon `ah session cancel` would talk to: an explicitly configured
    /// server, or this host's running local daemon. Never starts one — a
    /// daemon that is not running has no live sessions to stop.
    pub(crate) fn discover(config: &crate::config::Config) -> Self {
        let args = crate::rest_cli::RestTargetArgs::default();
        if crate::rest_cli::resolve_target_endpoint(&args, config)
            == crate::rest_cli::TargetEndpoint::LocalDaemon
        {
            let pid_file = crate::daemon::resolve_active_pid_file_path();
            match crate::daemon::read_pid_file_opt(&pid_file) {
                Ok(None) => return Self::NoDaemon,
                Ok(Some(daemon)) if !crate::daemon::is_pid_alive(daemon.pid) => {
                    return Self::NoDaemon;
                }
                Ok(Some(_)) => {}
                Err(error) => {
                    return Self::Unreachable(format!(
                        "could not read the daemon pid file {}: {error:#}",
                        pid_file.display()
                    ));
                }
            }
        }
        match args.client_or_local_daemon(config) {
            Ok(target) => Self::Daemon(Box::new(RestReviewerSessions(target))),
            Err(error) => Self::Unreachable(format!("{error:#}")),
        }
    }
}

/// [`ReviewerSessionControl`] over the daemon's REST API — the same calls as
/// `ah session view` and `ah session cancel`.
struct RestReviewerSessions(crate::rest_cli::RestTarget);

#[async_trait::async_trait]
impl ReviewerSessionControl for RestReviewerSessions {
    async fn status(&self, session_id: &str) -> anyhow::Result<Option<SessionStatus>> {
        #[derive(Deserialize)]
        struct Status {
            status: SessionStatus,
        }
        let path = session_path(session_id)?;
        Ok(self.0.get_json_optional::<Status>(&path).await?.map(|session| session.status))
    }

    async fn cancel(&self, session_id: &str) -> anyhow::Result<()> {
        self.0.delete_empty_ok(&session_path(session_id)?).await.map(|_| ())
    }
}

/// `/api/v1/sessions/<id>`, for an id read from a run manifest — refused unless
/// it is spelled like a session id, so a manifest cannot address another route.
fn session_path(session_id: &str) -> anyhow::Result<String> {
    if session_id.is_empty()
        || !session_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        || session_id.starts_with('.')
    {
        anyhow::bail!("{session_id:?} is not a session id");
    }
    Ok(format!("/api/v1/sessions/{session_id}"))
}

/// Stop every reviewer session of `targets` and wait — at most `wait` — for
/// each to be terminal. Returns the reviewers whose session could not be
/// confirmed stopped, with why; their workspaces must not be released.
///
/// A daemon that is not running means no live session, and a daemon that does
/// not know a session id is not running it. A target with no session id comes
/// from a manifest written before reviewers were daemon sessions, and has
/// nothing to stop. With `dry_run` nothing is cancelled and nothing refused:
/// what would be stopped is printed.
pub async fn stop_reviewer_sessions(
    targets: &[ReviewWorkspaceCleanupTarget],
    sessions: &ReviewerSessions,
    wait: Duration,
    poll: Duration,
    dry_run: bool,
) -> Vec<(String, String)> {
    let with_session: Vec<(&str, &str)> = targets
        .iter()
        .filter_map(|target| {
            let id = target.session_id.as_deref().map(str::trim).filter(|id| !id.is_empty())?;
            Some((target.reviewer.as_str(), id))
        })
        .collect();
    let control = match sessions {
        _ if with_session.is_empty() => return Vec::new(),
        ReviewerSessions::NoDaemon => return Vec::new(),
        ReviewerSessions::Unreachable(why) => {
            if dry_run {
                println!("Would KEEP every reviewer workspace with a session: {why}");
                return Vec::new();
            }
            return with_session
                .iter()
                .map(|(reviewer, id)| {
                    (
                        (*reviewer).to_string(),
                        format!("could not confirm its session {id} has stopped: {why}"),
                    )
                })
                .collect();
        }
        ReviewerSessions::Daemon(control) => control.as_ref(),
    };

    let mut not_stopped = Vec::new();
    let mut pending: Vec<(&str, &str, String)> = Vec::new();
    for (reviewer, id) in with_session {
        match control.status(id).await {
            Ok(None) => {}
            Ok(Some(status)) if status.is_terminal() => {}
            Ok(Some(status)) if dry_run => {
                println!(
                    "Would stop {reviewer}'s session {id} ({status}) before releasing its workspace"
                );
            }
            Ok(Some(status)) => {
                println!(
                    "Stopping {reviewer}'s session {id} ({status}) before releasing its workspace"
                );
                // A failed cancel is not yet a refusal: the session may be
                // ending on its own, which the wait below sees.
                let cancelled = control.cancel(id).await.err();
                pending.push((
                    reviewer,
                    id,
                    match cancelled {
                        Some(error) => format!("cancelling it failed ({error:#})"),
                        None => format!("it was {status} and was cancelled"),
                    },
                ));
            }
            Err(error) if dry_run => {
                println!(
                    "Would KEEP {reviewer}'s workspace: could not read its session {id}: {error:#}"
                );
            }
            Err(error) => not_stopped.push((
                reviewer.to_string(),
                format!("could not read its session {id}: {error:#}"),
            )),
        }
    }

    let deadline = tokio::time::Instant::now() + wait;
    while !pending.is_empty() {
        let mut still = Vec::new();
        for (reviewer, id, what) in pending {
            match control.status(id).await {
                Ok(None) => {}
                Ok(Some(status)) if status.is_terminal() => {}
                Ok(Some(status)) => still.push((reviewer, id, format!("{what}; still {status}"))),
                Err(error) => still.push((
                    reviewer,
                    id,
                    format!("{what}; could not read it: {error:#}"),
                )),
            }
        }
        pending = still;
        if pending.is_empty() || tokio::time::Instant::now() >= deadline {
            break;
        }
        tokio::time::sleep(poll).await;
    }
    for (reviewer, id, what) in pending {
        not_stopped.push((
            reviewer.to_string(),
            format!(
                "its session {id} was not confirmed stopped within {}s ({what}); stop it with \
                 `ah session cancel {id}` and run the cleanup again",
                wait.as_secs()
            ),
        ));
    }
    not_stopped
}

/// Debug builds only: the program that releases a reviewer's workspace
/// (`<program> agent workspace cleanup --cleanup-token …`) in place of this
/// `ah`. The test seam for `ah review cleanup`'s release decisions — a recorder
/// in its place makes the log of what would have been destroyed the ground
/// truth, with no snapshot provider involved. Ignored by release builds.
pub const WORKSPACE_RELEASER_TEST_ENV: &str = "AH_TEST_REVIEW_WORKSPACE_RELEASER";

/// The `ah` that releases a run's workspaces: this very executable, never
/// whatever `ah` is on `PATH` or in `AH_BIN`, either of which may be an older
/// installation than the one tearing the run down.
fn workspace_releaser() -> anyhow::Result<PathBuf> {
    #[cfg(debug_assertions)]
    if let Some(program) = std::env::var_os(WORKSPACE_RELEASER_TEST_ENV).filter(|p| !p.is_empty()) {
        return Ok(PathBuf::from(program));
    }
    Ok(std::env::current_exe()?)
}

pub(crate) fn review_window_title(run_dir: &Path) -> String {
    format!(
        "ah-review-{}",
        run_dir.file_name().and_then(|name| name.to_str()).unwrap_or("security")
    )
}

/// Close the multiplexer windows this run laid its reviewers out in.
///
/// Cosmetic: a pane runs `ah session watch` on a reviewer's daemon session, so
/// killing it stops the viewer and not the reviewer — that is
/// [`stop_reviewer_sessions`]' job.
pub(crate) async fn close_review_windows(run_dir: &Path, dry_run: bool) -> anyhow::Result<()> {
    let title = review_window_title(run_dir);
    let tmux = match ah_mux::tmux::TmuxMultiplexer::new() {
        Ok(tmux) => tmux,
        Err(error) => {
            tracing::debug!("tmux unavailable while cleaning review windows: {error}");
            return Ok(());
        }
    };
    let windows = match tmux.list_windows(Some(&title)) {
        Ok(windows) => windows,
        Err(error) => {
            tracing::debug!("failed to list tmux review windows for cleanup: {error}");
            return Ok(());
        }
    };

    let mut failures = Vec::new();
    for window in windows {
        if dry_run {
            println!("Would close review tmux window: {window}");
            continue;
        }
        let output = ah_mux::tmux::tmux_command()
            .args(["kill-window", "-t", &window])
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .reliable_output()
            .with_context(|| format!("failed to close review tmux window {window}"))?;
        if !output.status.success() {
            failures.push(format!(
                "failed to close review tmux window {window}: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
    }

    if failures.is_empty() {
        Ok(())
    } else {
        anyhow::bail!("{}", failures.join("\n"));
    }
}

/// Make every workspace of this run outlive this process.
pub(crate) async fn preserve_review_workspaces_past_this_process(
    targets: &[ReviewWorkspaceCleanupTarget],
    dry_run: bool,
) {
    for target in targets {
        preserve_review_workspace_past_this_process(target, dry_run).await;
    }
}

/// Make one kept workspace outlive this process.
///
/// A reviewer workspace is allocated by the daemon's executor, which provisions
/// a session's workspace by running `ah branch create` with
/// `AH_BRANCH_EPHEMERAL_OWNER=1` (`crates/ah-rest-server/src/executor.rs`).
/// That is right for the common case: the run collects the reviewer's work and
/// the clone should not outlive it and accumulate. The mechanism that
/// implements it is a detached owner-liveness worker bound to the process that
/// ran `ah branch create` — the daemon — and on owner death it runs
/// `ah agent workspace cleanup` unconditionally: it consults neither
/// `--keep-workspaces` nor [`review_teardown_decision`]. So a workspace this
/// function is not called for is destroyed the next time that daemon exits (a
/// restart, an upgrade), however loudly the run said it was keeping it.
///
/// `preserve_workspace_past_owner` promotes the workspace's durable resource
/// intent from session-owned to persistent, which is the same class
/// `ah branch create` gives a user-created branch: the worker stops treating
/// owner death as authority to destroy it, the reconciler stops reclaiming it on
/// a salvage window, and it is removed only by an explicit `ah branch rm`. It
/// stays listed by `ah branch resources` and flagged there once idle, so this
/// converts a lost fix into a branch someone has to clean up — not into an
/// invisible leak.
///
/// Best-effort by construction, and warns rather than fails: the caller is
/// already in the business of *keeping* this workspace, and turning a failure to
/// upgrade its lifetime into a hard error would replace a workspace that may
/// still be destroyed with one that certainly is not reported at all. The
/// failure is loud enough to act on while the workspace still exists.
pub(crate) async fn preserve_review_workspace_past_this_process(
    target: &ReviewWorkspaceCleanupTarget,
    dry_run: bool,
) {
    let Some(token) = target.cleanup_token.as_deref().filter(|token| !token.is_empty()) else {
        return;
    };
    if dry_run {
        println!(
            "Would preserve {}'s workspace past this process: ah agent workspace preserve --cleanup-token {} --exec-path {}",
            target.reviewer,
            display_arg(token),
            target.exec_path.display()
        );
        return;
    }
    match crate::agent::workspace::preserve_workspace_past_owner(token, &target.exec_path).await {
        Ok(Some(intent)) => println!(
            "{}'s workspace will survive this process: branch {} is now {}; remove it with `ah branch rm {}`.",
            target.reviewer, intent.branch_id, intent.resource_kind, intent.branch_id
        ),
        Ok(None) => {}
        Err(error) => tracing::warn!(
            "could not make {}'s workspace {} outlive this process; it may be released when this \
             process exits, so collect anything it holds now: {error:#}",
            target.reviewer,
            target.exec_path.display()
        ),
    }
}

pub(crate) async fn cleanup_review_workspaces(
    targets: &[ReviewWorkspaceCleanupTarget],
    repo_root: &Path,
    ah: &Path,
    keep_workspaces: bool,
    dry_run: bool,
) -> anyhow::Result<()> {
    if keep_workspaces {
        println!("Keeping reviewer workspaces because --keep-workspaces is set.");
        // Kept means kept after this process is gone, too — see
        // `preserve_review_workspace_past_this_process`.
        preserve_review_workspaces_past_this_process(targets, dry_run).await;
        return Ok(());
    }

    // Every target gets an attempt. A failure to even *launch* a cleanup —
    // `spawn` returning ENOMEM under memory pressure, a missing run binary, a
    // git invocation that cannot start — used to propagate with `?` from inside
    // this loop, which abandoned cleanup for every reviewer after the failing
    // one and left their snapshots and clones on the substrate. Observed on
    // 2026-09-24: a nine-reviewer ZFS run was interrupted, cleaned three
    // workspaces, hit a spawn failure, and left six clones plus six origin
    // snapshots behind with their intents stuck in `terminating`.
    //
    // So: record each target's error and keep going. The aggregated error is
    // still returned at the end, so nothing is silently swallowed — the caller
    // reports it — but one unlucky target can no longer strand the others.
    let mut failures = Vec::new();
    for target in targets {
        // Nothing is released until its commits are in the caller's repository.
        // `review_teardown_decision` states that as a property of the workspace
        // instead of trusting an earlier step to have set a flag, which is what
        // failed on the ZFS run this guard was written for.
        if let ReviewTeardownDecision::Preserve { reason } =
            review_teardown_decision(repo_root, &ReviewerBranchToCollect::from(target))
        {
            if dry_run {
                println!(
                    "Would KEEP {}'s workspace {}: {reason}",
                    target.reviewer,
                    target.exec_path.display()
                );
            } else {
                println!(
                    "Keeping {}'s workspace {} — it holds commits this repository does not have.",
                    target.reviewer,
                    target.exec_path.display()
                );
                // Refusing to release it is only half of keeping it: see
                // `preserve_review_workspace_past_this_process`.
                preserve_review_workspace_past_this_process(target, dry_run).await;
                failures.push(format!(
                    "refused to release {}'s workspace: {reason}",
                    target.reviewer
                ));
            }
            continue;
        }
        if let Some(token) = target.cleanup_token.as_deref().filter(|token| !token.is_empty()) {
            if dry_run {
                println!(
                    "Would clean {} workspace: ah agent workspace cleanup --cleanup-token {} --exec-path {}",
                    target.reviewer,
                    display_arg(token),
                    target.exec_path.display()
                );
            } else {
                let spawned = Command::new(ah)
                    .args([
                        "agent",
                        "workspace",
                        "cleanup",
                        "--cleanup-token",
                        token,
                        "--exec-path",
                    ])
                    .arg(&target.exec_path)
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .output()
                    .await;
                match spawned {
                    Ok(output) if output.status.success() => {}
                    Ok(output) => failures.push(format!(
                        "{} workspace cleanup failed: {}",
                        target.reviewer,
                        String::from_utf8_lossy(&output.stderr).trim()
                    )),
                    Err(error) => failures.push(format!(
                        "failed to run workspace cleanup for {}: {error}",
                        target.reviewer
                    )),
                }
            }
        }

        if let Some(branch) =
            target.task_branch.as_deref().filter(|branch| branch.starts_with("ah-review-"))
        {
            if dry_run {
                println!("Would delete temporary review branch: {branch}");
            } else {
                let exists = Command::new("git")
                    .arg("-C")
                    .arg(repo_root)
                    .args(["show-ref", "--verify", "--quiet"])
                    .arg(format!("refs/heads/{branch}"))
                    .status()
                    .await;
                match exists {
                    // Already gone: nothing to delete.
                    Ok(status) if !status.success() => continue,
                    Ok(_) => {}
                    Err(error) => {
                        failures.push(format!("failed to check review branch {branch}: {error}"));
                        continue;
                    }
                }
                let output = Command::new("git")
                    .arg("-C")
                    .arg(repo_root)
                    .args(["branch", "-D", branch])
                    .stdout(Stdio::null())
                    .stderr(Stdio::piped())
                    .output()
                    .await;
                match output {
                    Ok(output) if output.status.success() => {}
                    Ok(output) => failures.push(format!(
                        "failed to delete review branch {branch}: {}",
                        String::from_utf8_lossy(&output.stderr).trim()
                    )),
                    Err(error) => {
                        failures.push(format!("failed to delete review branch {branch}: {error}"))
                    }
                }
            }
        }
    }

    if failures.is_empty() {
        Ok(())
    } else {
        anyhow::bail!("{}", failures.join("\n"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_process_output::ReliableOutput;

    #[test]
    #[serial_test::parallel(env)]
    fn review_window_title_uses_run_directory_name() {
        assert_eq!(
            review_window_title(Path::new("/tmp/ah-review/run-123")),
            "ah-review-run-123"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn review_cleanup_ignores_already_deleted_review_branch() {
        let dir = tempfile::tempdir().expect("temp dir");
        let target = ReviewWorkspaceCleanupTarget {
            reviewer: "security-auth".to_string(),
            session_id: None,
            exec_path: dir.path().join("missing-worktree"),
            cleanup_token: None,
            task_branch: Some("ah-review-security-auth-missing".to_string()),
            base_commit: None,
            status_file: None,
            report_file: None,
            verdict: None,
        };

        cleanup_review_workspaces(&[target], Path::new("."), Path::new("ah"), false, false)
            .await
            .expect("missing review branch should be treated as already clean");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn review_cleanup_deletes_temp_review_branch_for_zfs_provider() {
        let dir = tempfile::tempdir().expect("temp dir");
        let repo = dir.path().join("repo");
        init_orphan_repo(&repo);
        let branch = "ah-review-security-lifecycle-zfs-cleanup";
        run_git_sync(&repo, &["branch", branch]);

        let target = ReviewWorkspaceCleanupTarget {
            reviewer: "security-lifecycle".to_string(),
            session_id: None,
            exec_path: dir.path().join("zfs-workspace"),
            cleanup_token: None,
            task_branch: Some(branch.to_string()),
            base_commit: None,
            status_file: None,
            report_file: None,
            verdict: None,
        };

        cleanup_review_workspaces(&[target], &repo, Path::new("ah"), false, false)
            .await
            .expect("zfs review branch should be cleaned");

        assert!(
            !list_branches(&repo).iter().any(|existing| existing == branch),
            "temporary review branch {branch} should be deleted for non-git providers"
        );
    }

    /// One reviewer's cleanup failing must not strand the others' resources.
    ///
    /// The per-target loop used to propagate a *launch* failure with `?`, so the
    /// first target that could not even start its cleanup command aborted the
    /// loop and every later reviewer kept its ZFS clone and origin snapshot.
    /// Observed for real on 2026-09-24: an interrupted nine-reviewer ZFS run
    /// released three workspaces and left six clones plus six snapshots behind,
    /// their intents stuck in `terminating`.
    ///
    /// The launch failure is injected deterministically by handing the
    /// cleanup a directory as its `ah` executable, which cannot be spawned.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn one_targets_cleanup_failure_does_not_strand_the_remaining_targets() {
        let dir = tempfile::tempdir().expect("temp dir");
        let repo = dir.path().join("repo");
        init_orphan_repo(&repo);

        // Make the private review executable a directory so building the
        // cleanup command fails for the target that has a cleanup token.
        let private_ah = dir.path().join("not-an-executable");
        fs::create_dir_all(&private_ah).expect("create bogus ah directory");

        let doomed = ReviewWorkspaceCleanupTarget {
            reviewer: "goal-adherence".to_string(),
            session_id: None,
            exec_path: dir.path().join("workspace-doomed"),
            // A token sends this target down the spawn path that used to `?`.
            cleanup_token: Some("zfs:cow-v2:10:snapshot::clone".to_string()),
            task_branch: None,
            base_commit: None,
            status_file: None,
            report_file: None,
            verdict: None,
        };

        // These two must still be cleaned even though `doomed` failed first.
        let survivors = ["ah-review-security-survivor", "ah-review-idioms-survivor"];
        for branch in survivors {
            run_git_sync(&repo, &["branch", branch]);
        }
        let mut targets = vec![doomed];
        for (index, branch) in survivors.iter().enumerate() {
            targets.push(ReviewWorkspaceCleanupTarget {
                reviewer: format!("survivor-{index}"),
                session_id: None,
                exec_path: dir.path().join(format!("workspace-{index}")),
                cleanup_token: None,
                task_branch: Some((*branch).to_string()),
                base_commit: None,
                status_file: None,
                report_file: None,
                verdict: None,
            });
        }

        let error = cleanup_review_workspaces(&targets, &repo, &private_ah, false, false)
            .await
            .expect_err("the failing target must still be reported");
        let message = format!("{error:#}");
        assert!(
            message.contains("goal-adherence"),
            "the aggregated error must name the failing reviewer: {message}"
        );

        // The point of the fix: the later targets were still processed.
        let remaining = list_branches(&repo);
        for branch in survivors {
            assert!(
                !remaining.iter().any(|existing| existing == branch),
                "{branch} was stranded by an earlier target's failure;                  remaining branches: {remaining:?}"
            );
        }
    }

    /// Every target is attempted even when *all* of them fail, and the error
    /// names each one, so an operator can see the full cleanup backlog in one
    /// pass instead of discovering it one reviewer at a time.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn every_failing_target_is_reported_not_just_the_first() {
        let dir = tempfile::tempdir().expect("temp dir");
        let repo = dir.path().join("repo");
        init_orphan_repo(&repo);
        let private_ah = dir.path().join("not-an-executable");
        fs::create_dir_all(&private_ah).expect("create bogus ah directory");

        let reviewers = ["security", "architecture", "corner-cases"];
        let targets: Vec<ReviewWorkspaceCleanupTarget> = reviewers
            .iter()
            .map(|reviewer| ReviewWorkspaceCleanupTarget {
                reviewer: (*reviewer).to_string(),
                session_id: None,
                exec_path: dir.path().join(format!("workspace-{reviewer}")),
                cleanup_token: Some("zfs:cow-v2:10:snapshot::clone".to_string()),
                task_branch: None,
                base_commit: None,
                status_file: None,
                report_file: None,
                verdict: None,
            })
            .collect();

        let error = cleanup_review_workspaces(&targets, &repo, &private_ah, false, false)
            .await
            .expect_err("all targets failed");
        let message = format!("{error:#}");
        for reviewer in reviewers {
            assert!(
                message.contains(reviewer),
                "{reviewer} missing from the aggregated cleanup error: {message}"
            );
        }
    }

    /// Helper for cleanup-orphan tests: run a git command in `dir`, panic on
    /// failure with rich diagnostics.
    fn run_git_sync(dir: &Path, args: &[&str]) {
        let output = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .reliable_output()
            .expect("run git");
        assert!(
            output.status.success(),
            "git {:?} in {} failed\nstdout:\n{}\nstderr:\n{}",
            args,
            dir.display(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn init_orphan_repo(repo: &Path) {
        fs::create_dir_all(repo).expect("repo dir");
        run_git_sync(repo, &["init", "-q", "-b", "main"]);
        run_git_sync(
            repo,
            &["config", "user.email", "review-orphans@example.invalid"],
        );
        run_git_sync(repo, &["config", "user.name", "Review Orphans"]);
        fs::write(repo.join("tracked.txt"), "committed\n").expect("write tracked file");
        run_git_sync(repo, &["add", "tracked.txt"]);
        run_git_sync(repo, &["commit", "-qm", "initial"]);
    }

    /// Provision a synthetic review run dir: create one worktree per reviewer
    /// with branch `ah-review-<reviewer>-<id>`, then write a
    /// `parallel-reviewers.json` manifest that points at those worktrees.
    fn provision_orphan_run(
        root: &Path,
        repo: &Path,
        run_id: &str,
        reviewers: &[&str],
    ) -> (PathBuf, Vec<PathBuf>, Vec<String>) {
        let run_dir = root.join(run_id);
        fs::create_dir_all(&run_dir).expect("run dir");

        let mut worktrees = Vec::new();
        let mut branches = Vec::new();
        let mut manifest_entries = Vec::new();
        for (idx, reviewer) in reviewers.iter().enumerate() {
            let branch = format!("ah-review-{}-{}-{}", reviewer, run_id, idx);
            let worktree = root.join(format!("worktrees/{run_id}-{reviewer}-{idx}"));
            fs::create_dir_all(worktree.parent().expect("parent")).expect("worktree parent");

            let mut cmd = std::process::Command::new("git");
            cmd.current_dir(repo)
                .args(["worktree", "add", "-b", &branch])
                .arg(&worktree)
                .arg("HEAD");
            let output = cmd.reliable_output().expect("git worktree add");
            assert!(
                output.status.success(),
                "git worktree add failed\nstdout:\n{}\nstderr:\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );

            worktrees.push(worktree.clone());
            branches.push(branch.clone());
            manifest_entries.push(serde_json::json!({
                "reviewer": reviewer,
                "workspace": worktree,
                // No cleanup_token: the agent workspace cleanup helper would
                // call a snapshot daemon that doesn't exist in this test. The
                // two-phase sweep removes the worktree in phase 2 instead.
                "cleanupToken": null,
                "workingCopy": "worktree",
                "provider": "git",
                "taskBranch": branch,
                "promptFile": run_dir.join(format!("{reviewer}.prompt.md")),
                "promptArchiveFile": run_dir.join(format!("{reviewer}.prompt.md")),
                "reportFile": run_dir.join(format!("{reviewer}.json")),
                "reportArchiveFile": run_dir.join(format!("{reviewer}.json")),
                "statusFile": run_dir.join(format!("{reviewer}.status")),
            }));
        }

        let manifest = serde_json::to_string_pretty(&manifest_entries).expect("manifest");
        fs::write(run_dir.join("parallel-reviewers.json"), manifest).expect("write manifest");

        (run_dir, worktrees, branches)
    }

    fn list_branches(repo: &Path) -> Vec<String> {
        let output = std::process::Command::new("git")
            .args(["branch", "--format=%(refname:short)"])
            .current_dir(repo)
            .reliable_output()
            .expect("git branch");
        assert!(output.status.success());
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(|line| line.trim().to_string())
            .filter(|line| !line.is_empty())
            .collect()
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn cleanup_orphans_removes_worktrees_and_branches_for_each_manifest() {
        let temp = tempfile::tempdir().expect("temp dir");
        let repo = temp.path().join("repo");
        init_orphan_repo(&repo);

        let root = temp.path().join("review-root");
        fs::create_dir_all(&root).expect("review root");

        let (_run1, run1_worktrees, run1_branches) =
            provision_orphan_run(&root, &repo, "run-a", &["security", "architecture"]);
        let (_run2, run2_worktrees, run2_branches) =
            provision_orphan_run(&root, &repo, "run-b", &["goal-adherence"]);

        for path in run1_worktrees.iter().chain(run2_worktrees.iter()) {
            assert!(
                path.exists(),
                "worktree {} should exist pre-sweep",
                path.display()
            );
        }
        let branches_before = list_branches(&repo);
        for branch in run1_branches.iter().chain(run2_branches.iter()) {
            assert!(
                branches_before.contains(branch),
                "branch {branch} should exist pre-sweep; have {branches_before:?}"
            );
        }

        cleanup_review_orphans_with_root(&root, &repo, &ReviewerSessions::NoDaemon, false)
            .await
            .expect("cleanup-orphans should succeed");

        for path in run1_worktrees.iter().chain(run2_worktrees.iter()) {
            assert!(
                !path.exists(),
                "worktree {} should be removed post-sweep",
                path.display()
            );
        }

        let branches_after = list_branches(&repo);
        for branch in run1_branches.iter().chain(run2_branches.iter()) {
            assert!(
                !branches_after.contains(branch),
                "branch {branch} should be deleted post-sweep; have {branches_after:?}"
            );
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn cleanup_orphans_dry_run_does_not_touch_anything() {
        let temp = tempfile::tempdir().expect("temp dir");
        let repo = temp.path().join("repo");
        init_orphan_repo(&repo);

        let root = temp.path().join("review-root");
        fs::create_dir_all(&root).expect("review root");

        let (_run, worktrees, branches) =
            provision_orphan_run(&root, &repo, "run-dry", &["security"]);

        cleanup_review_orphans_with_root(&root, &repo, &ReviewerSessions::NoDaemon, true)
            .await
            .expect("cleanup-orphans --dry-run should succeed");

        for path in &worktrees {
            assert!(
                path.exists(),
                "worktree {} should be untouched in dry-run",
                path.display()
            );
        }
        let branches_after = list_branches(&repo);
        for branch in &branches {
            assert!(
                branches_after.contains(branch),
                "branch {branch} should be untouched in dry-run; have {branches_after:?}"
            );
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn cleanup_orphans_sweeps_worktrees_without_manifest() {
        // Phase-2 coverage: a worktree on an `ah-review-*` branch exists, but
        // no manifest under `root` references it. The sweep must still remove
        // it.
        let temp = tempfile::tempdir().expect("temp dir");
        let repo = temp.path().join("repo");
        init_orphan_repo(&repo);

        let root = temp.path().join("review-root");
        fs::create_dir_all(&root).expect("review root");

        let orphan = root.join("phase2-orphan");
        run_git_sync(
            &repo,
            &[
                "worktree",
                "add",
                "-b",
                "ah-review-security-no-manifest",
                orphan.to_str().expect("utf8 path"),
                "HEAD",
            ],
        );
        assert!(orphan.exists());

        cleanup_review_orphans_with_root(&root, &repo, &ReviewerSessions::NoDaemon, false)
            .await
            .expect("phase-2 sweep should succeed");

        assert!(!orphan.exists(), "phase-2 orphan worktree should be gone");
        let branches_after = list_branches(&repo);
        assert!(
            !branches_after.contains(&"ah-review-security-no-manifest".to_string()),
            "phase-2 orphan branch should be deleted; have {branches_after:?}"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn cleanup_orphans_phase1_failure_does_not_block_phase2() {
        // Manifest A has a worktree whose path is correct, but the manifest is
        // for a different (still-managed) worktree set; manifest B is broken
        // JSON. The sweep should still remove an unrelated phase-2 orphan.
        let temp = tempfile::tempdir().expect("temp dir");
        let repo = temp.path().join("repo");
        init_orphan_repo(&repo);

        let root = temp.path().join("review-root");
        fs::create_dir_all(&root).expect("review root");

        // Broken manifest: invalid JSON.
        let broken_dir = root.join("broken");
        fs::create_dir_all(&broken_dir).expect("broken dir");
        fs::write(broken_dir.join("parallel-reviewers.json"), "{not json}")
            .expect("write broken manifest");

        // Phase-2 orphan with no manifest.
        let orphan = root.join("orphan-worktree");
        run_git_sync(
            &repo,
            &[
                "worktree",
                "add",
                "-b",
                "ah-review-architecture-stranded",
                orphan.to_str().expect("utf8 path"),
                "HEAD",
            ],
        );

        let err =
            cleanup_review_orphans_with_root(&root, &repo, &ReviewerSessions::NoDaemon, false)
                .await
                .expect_err("broken manifest should surface as error");
        let message = err.to_string();
        // Match the manifest's logical path regardless of the host's
        // native path separator; on Windows the formatter renders it
        // with backslashes (`broken\parallel-reviewers.json`).
        assert!(
            (message.contains("broken/parallel-reviewers.json")
                || message.contains("broken\\parallel-reviewers.json")),
            "error should mention broken manifest, got: {message}"
        );

        // Phase 2 must still have run.
        assert!(
            !orphan.exists(),
            "phase-2 orphan should be removed even when phase 1 has errors"
        );
        let branches_after = list_branches(&repo);
        assert!(
            !branches_after.contains(&"ah-review-architecture-stranded".to_string()),
            "phase-2 branch should be deleted; have {branches_after:?}"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn cleanup_orphans_skips_unrelated_branches() {
        // A worktree on a branch NOT prefixed with `ah-review-` must never be
        // touched, even if it lives under the review root.
        let temp = tempfile::tempdir().expect("temp dir");
        let repo = temp.path().join("repo");
        init_orphan_repo(&repo);

        let root = temp.path().join("review-root");
        fs::create_dir_all(&root).expect("review root");

        let unrelated = root.join("feature-branch-worktree");
        run_git_sync(
            &repo,
            &[
                "worktree",
                "add",
                "-b",
                "feature/important-work",
                unrelated.to_str().expect("utf8 path"),
                "HEAD",
            ],
        );

        cleanup_review_orphans_with_root(&root, &repo, &ReviewerSessions::NoDaemon, false)
            .await
            .expect("sweep over empty root should succeed");

        assert!(unrelated.exists(), "unrelated worktree must not be removed");
        let branches_after = list_branches(&repo);
        assert!(
            branches_after.contains(&"feature/important-work".to_string()),
            "unrelated branch must not be deleted; have {branches_after:?}"
        );
    }

    // -----------------------------------------------------------------------
    // A reviewer's daemon session is stopped before its workspace is released
    // -----------------------------------------------------------------------

    /// A daemon double: each session's status, and every call made, in order.
    #[derive(Default)]
    struct FakeDaemon {
        statuses: std::sync::Mutex<std::collections::HashMap<String, SessionStatus>>,
        /// Whether a cancelled session goes terminal (a wedged one does not).
        cancel_stops: bool,
        calls: std::sync::Mutex<Vec<String>>,
    }

    impl FakeDaemon {
        fn with(sessions: &[(&str, SessionStatus)], cancel_stops: bool) -> std::sync::Arc<Self> {
            std::sync::Arc::new(Self {
                statuses: std::sync::Mutex::new(
                    sessions
                        .iter()
                        .map(|(id, status)| ((*id).to_string(), status.clone()))
                        .collect(),
                ),
                cancel_stops,
                calls: std::sync::Mutex::default(),
            })
        }

        fn calls(&self) -> Vec<String> {
            self.calls.lock().expect("calls").clone()
        }
    }

    struct SharedFakeDaemon(std::sync::Arc<FakeDaemon>);

    #[async_trait::async_trait]
    impl ReviewerSessionControl for SharedFakeDaemon {
        async fn status(&self, session_id: &str) -> anyhow::Result<Option<SessionStatus>> {
            self.0.calls.lock().expect("calls").push(format!("status {session_id}"));
            Ok(self.0.statuses.lock().expect("statuses").get(session_id).cloned())
        }

        async fn cancel(&self, session_id: &str) -> anyhow::Result<()> {
            self.0.calls.lock().expect("calls").push(format!("cancel {session_id}"));
            if self.0.cancel_stops {
                self.0
                    .statuses
                    .lock()
                    .expect("statuses")
                    .insert(session_id.to_string(), SessionStatus::Cancelled);
            }
            Ok(())
        }
    }

    fn daemon(fake: &std::sync::Arc<FakeDaemon>) -> ReviewerSessions {
        ReviewerSessions::Daemon(Box::new(SharedFakeDaemon(std::sync::Arc::clone(fake))))
    }

    /// One reviewer with a branch of its own in `repo` and a daemon session.
    fn reviewer_with_session(
        repo: &Path,
        dir: &Path,
        reviewer: &str,
        session: Option<&str>,
    ) -> ReviewWorkspaceCleanupTarget {
        let branch = format!("ah-review-{reviewer}-sessions");
        run_git_sync(repo, &["branch", &branch]);
        ReviewWorkspaceCleanupTarget {
            reviewer: reviewer.to_string(),
            session_id: session.map(str::to_string),
            // Never a checkout, so the content invariant allows the release and
            // only the session decides.
            exec_path: dir.join(format!("workspace-{reviewer}")),
            cleanup_token: None,
            task_branch: Some(branch),
            base_commit: None,
            status_file: None,
            report_file: None,
            verdict: None,
        }
    }

    /// The bug this closes: a run whose owner was SIGKILLed reads `Finished`,
    /// but its reviewers are daemon sessions and are still running. The release
    /// path cancels a live reviewer's session and waits for it to be terminal
    /// BEFORE it releases the workspace; a session already over is left alone.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_live_reviewer_session_is_stopped_before_its_workspace_is_released() {
        let dir = tempfile::tempdir().expect("temp dir");
        let repo = dir.path().join("repo");
        init_orphan_repo(&repo);
        let live = reviewer_with_session(&repo, dir.path(), "security", Some("s-live"));
        let done = reviewer_with_session(&repo, dir.path(), "idioms", Some("s-done"));
        let fake = FakeDaemon::with(
            &[
                ("s-live", SessionStatus::Running),
                ("s-done", SessionStatus::Completed),
            ],
            true,
        );

        cleanup_review_run_resources(
            &[live.clone(), done.clone()],
            &repo,
            dir.path(),
            &ReviewRunLifetime::Finished,
            &daemon(&fake),
            false,
            false,
        )
        .await
        .expect("a stopped session's workspace is released");

        let calls = fake.calls();
        assert!(calls.contains(&"cancel s-live".to_string()), "{calls:?}");
        assert!(
            !calls.contains(&"cancel s-done".to_string()),
            "a terminal session is not cancelled: {calls:?}"
        );
        let last_cancel = calls.iter().position(|call| call == "cancel s-live").expect("cancel");
        assert!(
            calls[last_cancel + 1..].contains(&"status s-live".to_string()),
            "the cancel must be confirmed by re-reading the session: {calls:?}"
        );
        let branches = list_branches(&repo);
        for target in [&live, &done] {
            let branch = target.task_branch.as_deref().expect("branch");
            assert!(
                !branches.iter().any(|existing| existing == branch),
                "{branch} should be released once its session stopped: {branches:?}"
            );
        }
    }

    /// A session that does not stop within the wait is a refusal for that
    /// reviewer alone, naming the session and how to stop it by hand.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_session_that_will_not_stop_is_reported_after_a_bounded_wait() {
        let fake = FakeDaemon::with(&[("s-wedged", SessionStatus::Running)], false);
        let target = ReviewWorkspaceCleanupTarget {
            reviewer: "security".to_string(),
            session_id: Some("s-wedged".to_string()),
            exec_path: PathBuf::from("/nonexistent/workspace"),
            cleanup_token: None,
            task_branch: None,
            base_commit: None,
            status_file: None,
            report_file: None,
            verdict: None,
        };
        let started = std::time::Instant::now();
        let refused = stop_reviewer_sessions(
            &[target],
            &daemon(&fake),
            Duration::from_millis(200),
            Duration::from_millis(20),
            false,
        )
        .await;
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the wait must be bounded"
        );
        assert_eq!(refused.len(), 1, "{refused:?}");
        assert_eq!(refused[0].0, "security");
        assert!(refused[0].1.contains("s-wedged"), "{refused:?}");
        assert!(
            refused[0].1.contains("ah session cancel s-wedged"),
            "{refused:?}"
        );
        assert!(fake.calls().contains(&"cancel s-wedged".to_string()));
    }

    /// A reviewer whose session cannot be confirmed stopped holds the whole
    /// run, as a live reviewer does under the lifetime rule: no workspace or
    /// branch is released — not even a peer's with no session at all — and the
    /// error is the typed one the orphan sweep keys on.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn an_unconfirmed_session_keeps_every_workspace_of_the_run() {
        let dir = tempfile::tempdir().expect("temp dir");
        let repo = dir.path().join("repo");
        init_orphan_repo(&repo);
        let with_session = reviewer_with_session(&repo, dir.path(), "security", Some("s-1"));
        let peer = reviewer_with_session(&repo, dir.path(), "idioms", None);

        let error = cleanup_review_run_resources(
            &[with_session.clone(), peer.clone()],
            &repo,
            dir.path(),
            &ReviewRunLifetime::Finished,
            &ReviewerSessions::Unreachable("connection refused".to_string()),
            false,
            false,
        )
        .await
        .expect_err("an unconfirmed session must be reported");
        assert!(
            error.downcast_ref::<ReviewerSessionsNotStopped>().is_some(),
            "{error:#}"
        );
        let message = format!("{error:#}");
        assert!(
            message.contains("security") && message.contains("s-1"),
            "{message}"
        );

        let branches = list_branches(&repo);
        for target in [&with_session, &peer] {
            assert!(
                branches.contains(target.task_branch.as_ref().expect("branch")),
                "{}'s branch must be kept while a reviewer may be running: {branches:?}",
                target.reviewer
            );
        }
    }

    /// No daemon running means no live session: the release proceeds without
    /// asking anything. A daemon that does not know a session is not running it.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn no_daemon_or_an_unknown_session_does_not_block_the_release() {
        let target = ReviewWorkspaceCleanupTarget {
            reviewer: "security".to_string(),
            session_id: Some("s-gone".to_string()),
            exec_path: PathBuf::from("/nonexistent/workspace"),
            cleanup_token: None,
            task_branch: None,
            base_commit: None,
            status_file: None,
            report_file: None,
            verdict: None,
        };
        let wait = Duration::from_millis(100);
        let poll = Duration::from_millis(10);
        assert!(
            stop_reviewer_sessions(
                std::slice::from_ref(&target),
                &ReviewerSessions::NoDaemon,
                wait,
                poll,
                false
            )
            .await
            .is_empty()
        );
        let fake = FakeDaemon::with(&[], true);
        assert!(
            stop_reviewer_sessions(&[target], &daemon(&fake), wait, poll, false)
                .await
                .is_empty()
        );
        assert_eq!(fake.calls(), vec!["status s-gone".to_string()]);
    }

    /// A dry run reads the sessions but cancels nothing and refuses nothing.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_dry_run_cancels_no_session() {
        let fake = FakeDaemon::with(&[("s-live", SessionStatus::Running)], true);
        let target = ReviewWorkspaceCleanupTarget {
            reviewer: "security".to_string(),
            session_id: Some("s-live".to_string()),
            exec_path: PathBuf::from("/nonexistent/workspace"),
            cleanup_token: None,
            task_branch: None,
            base_commit: None,
            status_file: None,
            report_file: None,
            verdict: None,
        };
        let refused = stop_reviewer_sessions(
            &[target],
            &daemon(&fake),
            Duration::from_millis(100),
            Duration::from_millis(10),
            true,
        )
        .await;
        assert!(refused.is_empty(), "{refused:?}");
        assert_eq!(fake.calls(), vec!["status s-live".to_string()]);
    }

    /// The orphan sweep: a run whose reviewer session cannot be confirmed
    /// stopped is as good as live, so phase 2 — which force-removes every
    /// `ah-review-*` worktree it sees — must not run, and the sweep must fail.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn cleanup_orphans_keeps_a_run_whose_reviewer_may_still_be_running() {
        let temp = tempfile::tempdir().expect("temp dir");
        let repo = temp.path().join("repo");
        init_orphan_repo(&repo);
        let root = temp.path().join("review-root");
        fs::create_dir_all(&root).expect("review root");
        let (run_dir, worktrees, branches) =
            provision_orphan_run(&root, &repo, "run-live-session", &["security"]);
        let manifest = run_dir.join("parallel-reviewers.json");
        let mut entries: Vec<serde_json::Value> =
            serde_json::from_str(&fs::read_to_string(&manifest).expect("read")).expect("parse");
        entries[0]["sessionId"] = serde_json::json!("s-orphan");
        fs::write(&manifest, serde_json::to_string(&entries).expect("json")).expect("write");

        let error = cleanup_review_orphans_with_root(
            &root,
            &repo,
            &ReviewerSessions::Unreachable("connection refused".to_string()),
            false,
        )
        .await
        .expect_err("a workspace kept for a possibly-live session must be reported");
        assert!(format!("{error:#}").contains("s-orphan"), "{error:#}");
        for path in &worktrees {
            assert!(path.exists(), "{} must survive the sweep", path.display());
        }
        let after = list_branches(&repo);
        for branch in &branches {
            assert!(after.contains(branch), "{branch} must survive: {after:?}");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_manifest_session_id_cannot_address_another_route() {
        assert_eq!(
            session_path("01J9-abc_d.e").expect("a session id"),
            "/api/v1/sessions/01J9-abc_d.e"
        );
        for bad in ["", "../tasks/x", "a/b", "..", "a?b", "a b"] {
            assert!(session_path(bad).is_err(), "{bad:?} must be refused");
        }
    }
}
