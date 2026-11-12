// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![allow(clippy::disallowed_methods)] // the review commands narrate themselves on stdout

//! `ah review merge <RUN_DIR>` — the coordinator merge every reviewer's branch
//! is handed to: each manifest entry's `taskBranch` merged into
//! `ah-review/<run-id>` off the one recorded base, the `--loop smart` resolver
//! at a conflict between reviewers (`super::conflict`, launched as a session of
//! the run's workflow task by `super::resolver`), the submodule publication
//! guard, and the `--merge-policy` / `--push-policy` completion step.
//!
//! One command for both callers: the review loop runs it at the end of every
//! prepared run (`--json`), and an operator runs it to retry a merge.

use super::conflict::{
    ReviewConflictLoop, ReviewConflictRequest, ReviewConflictResolution, ReviewConflictSide,
    resolve_review_conflict, review_loop_resolves_conflicts,
};
use super::{ReviewMergeArgs, ReviewMergePolicy, ReviewPushPolicy};
use crate::session_report::harvest_narrative;
use ah_lib_loader::AhLib;
use ah_notification_routing::TerminalOutcome;
use ah_process_output::ReliableOutput;
use anyhow::Context as _;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use tokio::process::Command;

use super::cleanup::*;
use super::invocation::*;
use super::subject::*;

/// Read `git rev-parse HEAD` from a workspace, returning `None` if the call
/// fails (not a git checkout, missing binary, etc.). Used to record the base
/// commit a reviewer's branch will be diffed against.
pub(crate) fn read_workspace_head(workspace: &Path) -> Option<String> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(workspace)
        .args(["rev-parse", "HEAD"])
        .reliable_output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let head = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if head.is_empty() { None } else { Some(head) }
}

/// What `ah review merge --json` prints: the merge step's whole account.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct MergeReport {
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    outcome: Option<ReviewMergeOutcome>,
    #[serde(skip_serializing_if = "Option::is_none")]
    failure_message: Option<String>,
    /// The completion policy's failure after a successful merge — the run's
    /// post-completion phase.
    #[serde(skip_serializing_if = "Option::is_none")]
    completion_error: Option<String>,
}

/// Every reviewer's side of a conflict, from the manifest the run wrote: the
/// loop's structured verdict, and the reviewer's own words from its report.
fn conflict_sides_from_manifest(
    targets: &[ReviewWorkspaceCleanupTarget],
) -> Vec<ReviewConflictSide> {
    targets
        .iter()
        .map(|target| {
            review_conflict_side(
                &target.reviewer,
                target.task_branch.as_deref(),
                target.verdict.as_deref(),
                target.report_file.as_deref(),
            )
        })
        .collect()
}

/// The coordinator merge `ah review merge <RUN_DIR>` runs, and — with
/// `--merge-policy on-pass` — the completion policy after it.
async fn merge_review_run_report(
    args: &ReviewMergeArgs,
    ah_lib: &AhLib,
    repo_root: &Path,
) -> anyhow::Result<MergeReport> {
    let loop_mode = super::conflict::validate_review_loop_mode(args.loop_mode)?;
    let targets = read_review_manifest(&args.run_dir)?;
    let original_head = capture_original_head(repo_root);
    let resolver = if super::conflict::review_loop_resolves_conflicts(loop_mode) {
        let sdk = super::resolver::WorkflowSdk::from_env().with_context(|| {
            format!(
                "--loop {} launches its conflict resolver as a session of the review's workflow \
                 task, and this `ah review merge` runs outside one; run it with --loop rigid to \
                 merge and hand any conflict to you",
                loop_mode.as_str()
            )
        })?;
        Some(super::resolver::SdkConflictResolver::new(
            sdk,
            &format!("{}", effective_review_launcher_agent(args.agent)).to_lowercase(),
            args.model.as_deref(),
            args.resolver_timeout.unwrap_or(super::resolver::DEFAULT_RESOLVER_TIMEOUT),
        )?)
    } else {
        None
    };
    let review_ah_lib = review_ah_lib_for_repo(ah_lib, repo_root);
    let resolver_loop = match resolver.as_ref() {
        None => None,
        Some(resolver) => {
            match review_ah_lib.load_path(super::conflict::REVIEW_CONFLICT_TEMPLATE_PATH) {
                Ok(template) => Some(ReviewConflictLoop {
                    mode: loop_mode,
                    agent: resolver,
                    template,
                    artifact_dir: args.run_dir.clone(),
                    check_override: args.resolution_check.clone(),
                    sides: conflict_sides_from_manifest(&targets),
                }),
                Err(error) => {
                    // Degrading to `rigid` rather than failing the merge: the
                    // reviewers have finished and their commits are collected, and a
                    // missing template is a broken `--ah-lib` base. Said out loud,
                    // because a mode that silently stopped being the mode the caller
                    // asked for is the defect this axis exists to make visible.
                    eprintln!(
                        "--loop {} could not load {} from ah-lib \
                     ({error}); this merge behaves as --loop rigid and a reviewer conflict will \
                     be handed to you.",
                        loop_mode.as_str(),
                        super::conflict::REVIEW_CONFLICT_TEMPLATE_PATH,
                    );
                    None
                }
            }
        }
    };
    let outcome = merge_review_branches_from_targets(
        repo_root,
        &args.run_dir,
        &targets,
        args.merge_policy,
        resolver_loop.as_ref(),
    )
    .await?;
    let failure_message = review_merge_failure_message(&outcome, repo_root);
    let completion_error = apply_review_completion_policy(
        repo_root,
        &Ok(outcome.clone()),
        original_head.as_ref(),
        args.start_head.as_deref(),
        args.merge_policy,
        args.push_policy,
    )
    .await
    .err()
    .map(|error| format!("{error:#}"));
    Ok(MergeReport {
        ok: true,
        error: None,
        outcome: Some(outcome),
        failure_message,
        completion_error,
    })
}

/// Implementation of `ah review merge <RUN_DIR>` — the coordinator merge a
/// review run hands its reviewers' branches to, and a retry of it against an
/// existing run directory (after a run aborted before its merge, or after
/// conflicts were resolved by hand).
pub(crate) async fn merge_review_run(args: ReviewMergeArgs, ah_lib: &AhLib) -> anyhow::Result<()> {
    let repo_root = git_repo_root()?;
    let report = merge_review_run_report(&args, ah_lib, &repo_root).await;
    if args.json {
        let document = match report {
            Ok(report) => report,
            Err(error) => MergeReport {
                ok: false,
                error: Some(format!("{error:#}")),
                outcome: None,
                failure_message: None,
                completion_error: None,
            },
        };
        let failed = !document.ok;
        println!(
            "{}",
            serde_json::to_string(&document).context("serialize the merge report")?
        );
        if failed {
            anyhow::bail!("{}", document.error.unwrap_or_default());
        }
        return Ok(());
    }
    let report = report?;
    if let Some(error) = report.completion_error {
        anyhow::bail!("{error}");
    }
    match report.outcome.unwrap_or(ReviewMergeOutcome::NothingToMerge) {
        ReviewMergeOutcome::Success {
            branch,
            head_commit,
            merged,
            ..
        } => {
            println!(
                "Merged {} reviewer branch(es) into {branch}{}.",
                merged.len(),
                head_commit.as_deref().map(|c| format!(" (HEAD {c})")).unwrap_or_default()
            );
            Ok(())
        }
        ReviewMergeOutcome::NothingToMerge => {
            println!(
                "No reviewer branches recorded in {}; nothing to merge.",
                args.run_dir.display()
            );
            Ok(())
        }
        ReviewMergeOutcome::Conflict {
            branch,
            worktree,
            merged,
            conflicted_with,
            conflicts,
        } => {
            anyhow::bail!(
                "coordinator merge into {branch} stopped on conflict while merging {conflicted_with}: \
                 {} file(s) conflicting, {} branch(es) already merged. \
                 Resolve manually with `git -C {} status` then `git -C {} commit` to finish.",
                conflicts.len(),
                merged.len(),
                worktree.display(),
                worktree.display()
            );
        }
    }
}

/// Per-plan target consumed by the coordinator merge step.
#[derive(Clone, Debug)]
pub struct ReviewMergeBranch {
    pub reviewer: String,
    pub task_branch: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum ReviewMergeOutcome {
    /// Every reviewer branch was merged cleanly. The coordinator branch is
    /// `branch` and its HEAD commit (if printed by `git rev-parse HEAD`) is
    /// `head_commit`.
    Success {
        branch: String,
        head_commit: Option<String>,
        merged: Vec<String>,
        /// One substrate-authored clause per decision point the loop settled on
        /// the way here, e.g. a reviewer conflict an agent resolved. Empty for
        /// `--loop rigid`, and empty for a `smart` run that never conflicted --
        /// which is what makes "this outcome was reached without a decision
        /// point" and "an agent settled one" distinguishable in the report.
        resolutions: Vec<String>,
    },
    /// No reviewer plan contributed a `task_branch` to merge (e.g. an
    /// in-place review). The coordinator branch is not created.
    NothingToMerge,
    /// A `git merge --no-ff` stopped on a conflict. `branch` is the
    /// coordinator branch, which is left in the MERGING state pointing at
    /// the conflicting reviewer's tentative merge. The previously-merged
    /// reviewers are listed in `merged`; the one that conflicted is in
    /// `conflicted_with`.
    Conflict {
        branch: String,
        worktree: PathBuf,
        merged: Vec<String>,
        conflicted_with: String,
        conflicts: Vec<String>,
    },
}

/// The run-level error a coordinator-merge outcome produces, or `None` when the
/// merge is not what failed.
///
/// One function rather than a `format!` at the call site because it is the
/// baseline `--loop rigid` is defined against: `ah review --loop rigid` must
/// produce *this* sentence, and a test that asserts it has to be able to reach
/// it. It is also what makes a conflict a non-zero exit -- `Some` becomes the
/// run's error -- so the message and the exit code cannot drift apart.
#[must_use]
pub fn review_merge_failure_message(
    outcome: &ReviewMergeOutcome,
    repo_root: &Path,
) -> Option<String> {
    match outcome {
        ReviewMergeOutcome::Success { .. } | ReviewMergeOutcome::NothingToMerge => None,
        ReviewMergeOutcome::Conflict {
            branch, conflicts, ..
        } => Some(format!(
            "coordinator merge into {branch} stopped on conflict ({} file(s)). \
             Resolve manually with `git -C {} status` and finish the merge.",
            conflicts.len(),
            repo_root.display()
        )),
    }
}

/// Compute the coordinator branch name for a run dir.
pub(crate) fn coordinator_branch_for_run(run_dir: &Path) -> String {
    let id = run_dir.file_name().and_then(|name| name.to_str()).unwrap_or("review");
    format!("ah-review/{id}")
}

pub(crate) fn coordinator_worktree_path(repo_root: &Path, branch: &str) -> PathBuf {
    let safe_branch: String = branch
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
                ch
            } else {
                '-'
            }
        })
        .collect();
    repo_root
        .join("target")
        .join("ah-review")
        .join("coordinator-worktrees")
        .join(safe_branch)
}

pub(crate) fn remove_coordinator_worktree(repo_root: &Path, worktree: &Path) -> anyhow::Result<()> {
    if !worktree.exists() {
        return Ok(());
    }
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["worktree", "remove", "--force"])
        .arg(worktree)
        .reliable_output()
        .with_context(|| {
            format!(
                "failed to remove stale coordinator worktree {}",
                worktree.display()
            )
        })?;
    if output.status.success() {
        return Ok(());
    }
    anyhow::bail!(
        "git worktree remove --force {} failed: {}",
        worktree.display(),
        String::from_utf8_lossy(&output.stderr).trim()
    );
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CoordinatorBranchMode {
    /// `--merge-policy manual`: create the coordinator branch and print the
    /// merge command for the caller.
    ManualHandoff,
    /// `--merge-policy on-pass`: land the coordinator branch automatically.
    AutoLanding,
}

impl CoordinatorBranchMode {
    /// Which coordinator behaviour a `--merge-policy` selects.
    #[must_use]
    pub fn from_merge_policy(policy: ReviewMergePolicy) -> Self {
        match policy {
            ReviewMergePolicy::Manual => Self::ManualHandoff,
            ReviewMergePolicy::OnPass => Self::AutoLanding,
        }
    }
}

/// Drive the per-branch merge. `branch` is the coordinator merge branch
/// (`ah-review/<run-id>`); `base` is the snapshot HEAD all reviewers
/// branched from. Each branch in `targets` is merged in order with
/// `git merge --no-ff`. On the first conflict, returns
/// `ReviewMergeOutcome::Conflict` with the partial state preserved.
///
/// On success the user's original branch (or detached HEAD commit) is
/// restored so the coordinator's `git switch -C` doesn't silently take
/// over the user's checkout. On conflict we leave the user on the
/// coordinator branch in `MERGING` state — they need it to resolve.
pub async fn merge_review_branches(
    repo_root: &Path,
    branch: &str,
    base: &str,
    targets: &[ReviewMergeBranch],
    mode: CoordinatorBranchMode,
    loop_: Option<&ReviewConflictLoop<'_>>,
) -> anyhow::Result<ReviewMergeOutcome> {
    // Refuse before touching the repository when a reviewer branch would land a
    // submodule pointer that only exists inside that reviewer's workspace. This
    // runs first so nothing is created, switched, or merged on a refusal.
    ensure_reviewer_gitlinks_published(repo_root, base, targets)?;

    // Capture where the user was BEFORE we move HEAD. We need this to
    // restore them on success (Bug G in the 2026-05-30 platform security
    // campaign findings).
    let original_head = capture_original_head(repo_root);

    // Build the coordinator merge in a dedicated worktree. This keeps the
    // caller's checkout untouched, which matters when the review runner is
    // invoked from a reviewer workspace that just committed fixes or when the
    // user has unrelated local edits in the original checkout.
    let coordinator_worktree = coordinator_worktree_path(repo_root, branch);
    if let Some(parent) = coordinator_worktree.parent() {
        fs::create_dir_all(parent).with_context(|| {
            format!(
                "failed to create coordinator worktree parent {}",
                parent.display()
            )
        })?;
    }
    remove_coordinator_worktree(repo_root, &coordinator_worktree)?;

    let add_worktree = std::process::Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["worktree", "add", "--force", "-B", branch])
        .arg(&coordinator_worktree)
        .arg(base)
        .reliable_output()
        .with_context(|| {
            format!(
                "failed to create coordinator worktree {} at {base}",
                coordinator_worktree.display()
            )
        })?;
    if !add_worktree.status.success() {
        anyhow::bail!(
            "git worktree add -B {branch} {} {base} failed: {}",
            coordinator_worktree.display(),
            String::from_utf8_lossy(&add_worktree.stderr).trim()
        );
    }

    let mut merged: Vec<String> = Vec::new();
    let mut resolutions: Vec<String> = Vec::new();
    for target in targets {
        // Captured before the merge moves HEAD, and used for exactly one thing:
        // rewinding to the conflicted merge when a `--loop smart` resolution is
        // refused, so the fallback leaves the state `--loop rigid` would have
        // left. Unused on the rigid path, which is why rigid cannot be
        // perturbed by it.
        let pre_merge_head = loop_
            .filter(|loop_| review_loop_resolves_conflicts(loop_.mode))
            .and_then(|_| coordinator_head(&coordinator_worktree));
        // `git merge --no-ff` records a merge commit even when fast-forward
        // would be possible; we want every reviewer's contribution visible
        // as a distinct merge in `git log` so the user can audit it.
        let merge = std::process::Command::new("git")
            .arg("-C")
            .arg(&coordinator_worktree)
            .args([
                "merge",
                "--no-ff",
                "-m",
                &format!("review: merge {} into coordinator", target.reviewer),
                &target.task_branch,
            ])
            .reliable_output()
            .with_context(|| {
                format!(
                    "failed to run git merge --no-ff {} into {branch}",
                    target.task_branch
                )
            })?;
        if merge.status.success() {
            merged.push(target.task_branch.clone());
            continue;
        }

        // Merge failed. The dominant failure mode is a conflict; detect
        // that by checking for unmerged paths via `git diff --name-only
        // --diff-filter=U`. If we don't see conflicts the merge failed
        // for some other reason (e.g. branch missing), abort the merge
        // and surface the error.
        let unmerged_output = std::process::Command::new("git")
            .arg("-C")
            .arg(&coordinator_worktree)
            .args(["diff", "--name-only", "--diff-filter=U"])
            .reliable_output()
            .with_context(|| {
                format!(
                    "failed to detect conflicts after git merge {} failed",
                    target.task_branch
                )
            })?;
        let conflicts: Vec<String> = String::from_utf8_lossy(&unmerged_output.stdout)
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(ToOwned::to_owned)
            .collect();

        if conflicts.is_empty() {
            // Not a conflict — surface the underlying error.
            let stderr = String::from_utf8_lossy(&merge.stderr);
            // Abort whatever partial merge state git left behind so the
            // repo is usable again.
            let _ = std::process::Command::new("git")
                .arg("-C")
                .arg(&coordinator_worktree)
                .args(["merge", "--abort"])
                .reliable_output();
            let _ = remove_coordinator_worktree(repo_root, &coordinator_worktree);
            anyhow::bail!(
                "git merge --no-ff {} into {branch} failed (not a conflict): {}",
                target.task_branch,
                stderr.trim()
            );
        }

        // The decision point. `specs/Long-Horizon-Task-Execution.md` § "STEP 4"
        // and the Manager agent's "Merge Fixes" step assign this conflict to an
        // agent; § Axis A says `smart` is the mode that injects one at a
        // decision point. `None` here is `--loop rigid`, and it falls straight
        // through to the block below — which is today's behaviour, byte for
        // byte, because nothing above this point has run.
        if let Some(loop_) = loop_ {
            if review_loop_resolves_conflicts(loop_.mode) {
                let request = ReviewConflictRequest {
                    coordinator_branch: branch.to_string(),
                    worktree: coordinator_worktree.clone(),
                    conflicted_reviewer: target.reviewer.clone(),
                    conflicted_branch: target.task_branch.clone(),
                    conflicts: conflicts.clone(),
                    merged: merged.clone(),
                };
                match resolve_review_conflict(loop_, &request).await {
                    ReviewConflictResolution::Landed { commit, note } => {
                        println!(
                            "\nCoordinator merge conflict resolved by --loop {}{}: {note}.",
                            loop_.mode.as_str(),
                            commit.as_deref().map(|c| format!(" (commit {c})")).unwrap_or_default(),
                        );
                        merged.push(target.task_branch.clone());
                        resolutions.push(note);
                        continue;
                    }
                    ReviewConflictResolution::Refused { reason } => {
                        println!(
                            "\n--- Reviewer conflict NOT resolved by --loop {} ---\n{reason}\n\
                             Falling back to --loop rigid's outcome: nothing was landed, every \
                             reviewer branch is preserved, and the conflict is yours to finish.",
                            loop_.mode.as_str()
                        );
                        // Put the worktree back into the conflicted merge the
                        // resolver was handed, so the instructions printed below
                        // describe the state the reader will actually find.
                        restore_conflicted_merge(
                            &coordinator_worktree,
                            pre_merge_head.as_deref(),
                            target,
                        );
                    }
                }
            }
        }

        // Make the conflict actionable. Per the user's request we do NOT
        // run `git merge --abort` here — the merge stays in the MERGING
        // state so the user can resolve it.
        println!(
            "\n--- Coordinator merge conflict ---\n\
             Branch: {branch}\n\
             Reviewer: {} (branch {})\n\
             Conflicting paths ({}):",
            target.reviewer,
            target.task_branch,
            conflicts.len()
        );
        for path in &conflicts {
            println!("  {path}");
        }
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(&coordinator_worktree)
            .args(["status"])
            .reliable_output();
        if let Ok(status) = status {
            println!(
                "\n--- git -C {} status ---\n{}",
                coordinator_worktree.display(),
                String::from_utf8_lossy(&status.stdout)
            );
        }
        println!(
            "\nResolve the conflict in {}, then `git -C {} commit` to finish the merge. \
             The coordinator branch {branch} can then be merged from your original checkout.",
            coordinator_worktree.display(),
            coordinator_worktree.display(),
        );

        return Ok(ReviewMergeOutcome::Conflict {
            branch: branch.to_string(),
            worktree: coordinator_worktree,
            merged,
            conflicted_with: target.task_branch.clone(),
            conflicts,
        });
    }

    let head_commit = std::process::Command::new("git")
        .arg("-C")
        .arg(&coordinator_worktree)
        .args(["rev-parse", "HEAD"])
        .reliable_output()
        .ok()
        .and_then(|out| {
            if out.status.success() {
                Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
            } else {
                None
            }
        });
    remove_coordinator_worktree(repo_root, &coordinator_worktree)?;

    // The dedicated coordinator worktree leaves the user's checkout untouched.
    let restored = original_head
        .as_ref()
        .map(original_head_label)
        .map(RestoreOutcome::Restored)
        .unwrap_or(RestoreOutcome::NoOriginalCaptured);
    let display = repo_root.display();
    match (head_commit.as_deref(), &restored) {
        (Some(commit), RestoreOutcome::Restored(target)) => match mode {
            CoordinatorBranchMode::ManualHandoff => {
                println!(
                    "Coordinator branch {branch} now at {commit}; restored your checkout to {target}. \
                         Next step: `git -C {display} merge {branch}`."
                );
            }
            CoordinatorBranchMode::AutoLanding => {
                println!(
                    "Coordinator branch {branch} now at {commit}; restored your checkout to {target}. \
                         Auto-merge policy will land it after reviewer verification."
                );
            }
        },
        (None, RestoreOutcome::Restored(target)) => match mode {
            CoordinatorBranchMode::ManualHandoff => {
                println!(
                    "Coordinator branch {branch} created; restored your checkout to {target}. \
                         Next step: `git -C {display} merge {branch}`."
                );
            }
            CoordinatorBranchMode::AutoLanding => {
                println!(
                    "Coordinator branch {branch} created; restored your checkout to {target}. \
                         Auto-merge policy will land it after reviewer verification."
                );
            }
        },
        (Some(commit), _) => match mode {
            CoordinatorBranchMode::ManualHandoff => {
                println!(
                    "Coordinator branch {branch} now at {commit}. \
                         Next step: `git -C {display} switch <your-branch> && git -C {display} merge {branch}`."
                );
            }
            CoordinatorBranchMode::AutoLanding => {
                println!(
                    "Coordinator branch {branch} now at {commit}, but ah could not restore the original checkout. \
                         Auto-merge policy will retry the restore before landing."
                );
            }
        },
        (None, _) => match mode {
            CoordinatorBranchMode::ManualHandoff => {
                println!(
                    "Coordinator branch {branch} created. \
                         Next step: `git -C {display} switch <your-branch> && git -C {display} merge {branch}`."
                );
            }
            CoordinatorBranchMode::AutoLanding => {
                println!(
                    "Coordinator branch {branch} created, but ah could not restore the original checkout. \
                         Auto-merge policy will retry the restore before landing."
                );
            }
        },
    }

    Ok(ReviewMergeOutcome::Success {
        branch: branch.to_string(),
        head_commit,
        merged,
        resolutions,
    })
}

/// One reviewer's side of a conflict, as the resolver is given it.
///
/// The two fields come from different places on purpose, and it is the same
/// split the run's `session.finished` makes:
///
/// * the **verdict** is the review loop's own, derived from structured facts —
///   whether the reviewer's session ran to an exit, and its machine-readable
///   report's `verdict` / `blocking_issues` — and recorded in the run manifest
///   (`verdict`), which is what makes it `Trust::Substrate`. A reviewer the
///   manifest gives no verdict never reached one, which is `cancelled` rather
///   than `failed`: telling the resolver a reviewer failed when it never ran
///   would have it resolve against a verdict nobody reached;
/// * the **narrative** is the report's `summary` prose, which quotes the
///   repository under review and is therefore `Trust::External`.
///
/// Deriving the verdict from the prose would collapse the two, and the resolver
/// would be taking a reviewer's word for whether that reviewer passed.
#[must_use]
pub fn review_conflict_side(
    reviewer: &str,
    branch: Option<&str>,
    verdict: Option<&str>,
    report_file: Option<&Path>,
) -> ReviewConflictSide {
    let verdict = match verdict.map(str::trim) {
        Some("succeeded") => TerminalOutcome::Succeeded,
        Some("cancelled") | None => TerminalOutcome::Cancelled,
        Some(_) => TerminalOutcome::Failed,
    };
    ReviewConflictSide {
        reviewer: reviewer.to_string(),
        branch: branch.map(ToOwned::to_owned),
        verdict: verdict.as_str().to_string(),
        report: report_file.and_then(harvest_narrative),
    }
}

/// The coordinator worktree's current HEAD, or `None` when it has none.
pub(crate) fn coordinator_head(worktree: &Path) -> Option<String> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(worktree)
        .args(["rev-parse", "HEAD"])
        .reliable_output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let head = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!head.is_empty()).then_some(head)
}

/// Rewind `worktree` to `pre_merge_head` and re-run the conflicting merge.
///
/// Called only when a `--loop smart` resolution was refused. Recreating the
/// conflict is how the fallback becomes *today's* outcome rather than a third
/// state: the resolver may have staged files, edited them, or committed, and the
/// message printed next tells the reader to resolve a merge and commit it. A
/// reader who finds a clean worktree instead has been handed an instruction that
/// does not apply.
///
/// Best-effort and deliberately non-fatal: the reviewer branches are the work
/// that must survive, and they are untouched by anything here. A failure is
/// warned about rather than returned, because turning a preserved-branches
/// outcome into an error would lose the conflict report the caller is about to
/// print.
pub(crate) fn restore_conflicted_merge(
    worktree: &Path,
    pre_merge_head: Option<&str>,
    target: &ReviewMergeBranch,
) {
    let Some(pre_merge_head) = pre_merge_head else {
        tracing::warn!(
            "could not rewind {} after a refused conflict resolution: the coordinator HEAD before              the merge was not recorded",
            worktree.display()
        );
        return;
    };
    let reset = std::process::Command::new("git")
        .arg("-C")
        .arg(worktree)
        .args(["reset", "--hard", pre_merge_head])
        .reliable_output();
    match reset {
        Ok(output) if output.status.success() => {}
        Ok(output) => {
            tracing::warn!(
                "git reset --hard {pre_merge_head} in {} failed after a refused conflict                  resolution: {}",
                worktree.display(),
                String::from_utf8_lossy(&output.stderr).trim()
            );
            return;
        }
        Err(error) => {
            tracing::warn!(
                "could not rewind {} after a refused conflict resolution: {error}",
                worktree.display()
            );
            return;
        }
    }
    let remerge = std::process::Command::new("git")
        .arg("-C")
        .arg(worktree)
        .args([
            "merge",
            "--no-ff",
            "-m",
            &format!("review: merge {} into coordinator", target.reviewer),
            &target.task_branch,
        ])
        .reliable_output();
    match remerge {
        // The whole point is that this *fails* with the same conflict. A
        // success means the tree changed under us; say so rather than let the
        // instructions below describe a state that is no longer there.
        Ok(output) if output.status.success() => tracing::warn!(
            "re-merging {} into {} after a refused conflict resolution succeeded, which it should              not have; the printed resolution steps may not match the worktree",
            target.task_branch,
            worktree.display()
        ),
        Ok(_) => {}
        Err(error) => tracing::warn!(
            "could not re-create the conflicted merge in {} after a refused resolution: {error}",
            worktree.display()
        ),
    }
}

/// Snapshot the user's HEAD before the coordinator merge moves it. We
/// prefer the branch name (so `git switch` lands the user back on the
/// same logical branch); fall back to the raw commit hash when HEAD is
/// detached.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind", content = "value")]
pub(crate) enum OriginalHead {
    Branch(String),
    DetachedCommit(String),
}

pub(crate) fn capture_original_head(repo_root: &Path) -> Option<OriginalHead> {
    let sym = std::process::Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["symbolic-ref", "--quiet", "--short", "HEAD"])
        .reliable_output()
        .ok()?;
    if sym.status.success() {
        let name = String::from_utf8_lossy(&sym.stdout).trim().to_string();
        if !name.is_empty() {
            return Some(OriginalHead::Branch(name));
        }
    }
    // Detached HEAD: record the commit so we can `git switch --detach <sha>`.
    let rev = std::process::Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["rev-parse", "HEAD"])
        .reliable_output()
        .ok()?;
    if !rev.status.success() {
        return None;
    }
    let sha = String::from_utf8_lossy(&rev.stdout).trim().to_string();
    if sha.is_empty() {
        None
    } else {
        Some(OriginalHead::DetachedCommit(sha))
    }
}

pub(crate) fn original_head_label(original: &OriginalHead) -> String {
    match original {
        OriginalHead::Branch(name) => name.clone(),
        OriginalHead::DetachedCommit(sha) => format!("detached @ {sha}"),
    }
}

pub(crate) enum RestoreOutcome {
    Restored(String),
    NoOriginalCaptured,
    Failed(String),
}

pub(crate) fn restore_original_head(
    repo_root: &Path,
    original: Option<&OriginalHead>,
) -> RestoreOutcome {
    let Some(original) = original else {
        return RestoreOutcome::NoOriginalCaptured;
    };
    let (args, label): (Vec<&str>, String) = match original {
        OriginalHead::Branch(name) => (vec!["switch", name.as_str()], name.clone()),
        OriginalHead::DetachedCommit(sha) => (
            vec!["switch", "--detach", sha.as_str()],
            format!("detached @ {sha}"),
        ),
    };
    match std::process::Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(&args)
        .reliable_output()
    {
        Ok(out) if out.status.success() => RestoreOutcome::Restored(label),
        Ok(out) => RestoreOutcome::Failed(String::from_utf8_lossy(&out.stderr).trim().to_string()),
        Err(err) => RestoreOutcome::Failed(err.to_string()),
    }
}

/// Manifest-driven merge: read `parallel-reviewers.json` under `run_dir` and
/// merge every reviewer's `task_branch` into `ah-review/<run-id>`. Used by
/// `ah review merge <RUN_DIR>` and the standalone re-run path.
/// The coordinator merge over a run's manifest entries: every entry's
/// `taskBranch` into `ah-review/<run-id>`, off the one recorded `baseCommit`.
pub(crate) async fn merge_review_branches_from_targets(
    repo_root: &Path,
    run_dir: &Path,
    targets: &[ReviewWorkspaceCleanupTarget],
    merge_policy: ReviewMergePolicy,
    loop_: Option<&ReviewConflictLoop<'_>>,
) -> anyhow::Result<ReviewMergeOutcome> {
    let merge_targets: Vec<ReviewMergeBranch> = targets
        .iter()
        .filter_map(|target| {
            target.task_branch.clone().map(|branch| ReviewMergeBranch {
                reviewer: target.reviewer.clone(),
                task_branch: branch,
            })
        })
        .collect();
    if merge_targets.is_empty() {
        return Ok(ReviewMergeOutcome::NothingToMerge);
    }
    let base = targets.iter().find_map(|target| target.base_commit.clone()).context(
        "coordinator merge requires at least one manifest entry to record a base commit",
    )?;
    let branch = coordinator_branch_for_run(run_dir);
    merge_review_branches(
        repo_root,
        &branch,
        &base,
        &merge_targets,
        CoordinatorBranchMode::from_merge_policy(merge_policy),
        loop_,
    )
    .await
}

pub(crate) async fn apply_review_completion_policy(
    repo_root: &Path,
    merge_result: &anyhow::Result<ReviewMergeOutcome>,
    original_head: Option<&OriginalHead>,
    review_start_head: Option<&str>,
    merge_policy: ReviewMergePolicy,
    push_policy: ReviewPushPolicy,
) -> anyhow::Result<()> {
    if merge_policy == ReviewMergePolicy::Manual {
        return Ok(());
    }

    let outcome = merge_result.as_ref().map_err(|error| {
        anyhow::anyhow!("cannot auto-merge because coordinator merge failed: {error:#}")
    })?;
    let ReviewMergeOutcome::Success { branch, .. } = outcome else {
        if matches!(outcome, ReviewMergeOutcome::NothingToMerge) {
            println!(
                "Auto-merge policy: no reviewer branches were produced; \
                 remote patch handoffs, if any, were applied during reviewer validation."
            );
            if push_policy == ReviewPushPolicy::OnPass
                && current_head_changed_since(repo_root, review_start_head)?
            {
                push_current_branch(repo_root).await?;
            }
        }
        return Ok(());
    };

    land_coordinator_branch(repo_root, branch, original_head)?;
    if push_policy == ReviewPushPolicy::OnPass {
        push_current_branch(repo_root).await?;
    }
    Ok(())
}

pub(crate) fn current_head_changed_since(
    repo_root: &Path,
    previous_head: Option<&str>,
) -> anyhow::Result<bool> {
    let Some(previous) = previous_head else {
        return Ok(false);
    };
    let current = read_workspace_head(repo_root)
        .with_context(|| format!("failed to inspect current HEAD in {}", repo_root.display()))?;
    Ok(current != previous)
}

pub(crate) fn land_coordinator_branch(
    repo_root: &Path,
    coordinator_branch: &str,
    original_head: Option<&OriginalHead>,
) -> anyhow::Result<()> {
    match restore_original_head(repo_root, original_head) {
        RestoreOutcome::Restored(target) => {
            println!(
                "Auto-merge policy: landing coordinator branch {coordinator_branch} into {target}."
            );
        }
        RestoreOutcome::NoOriginalCaptured => {
            anyhow::bail!(
                "cannot auto-merge coordinator branch {coordinator_branch}: original checkout was not captured"
            );
        }
        RestoreOutcome::Failed(error) => {
            anyhow::bail!(
                "cannot auto-merge coordinator branch {coordinator_branch}: failed to restore original checkout: {error}"
            );
        }
    }

    let current_branch = current_branch_name(repo_root).unwrap_or_else(|| "detached HEAD".into());
    if current_branch == coordinator_branch {
        anyhow::bail!(
            "refusing to auto-merge {coordinator_branch} while the coordinator branch is checked out"
        );
    }

    let merge = std::process::Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args([
            "merge",
            "--no-ff",
            "-m",
            &format!("review: land {coordinator_branch}"),
            coordinator_branch,
        ])
        .reliable_output()
        .with_context(|| {
            format!(
                "failed to run git merge --no-ff {coordinator_branch} in {}",
                repo_root.display()
            )
        })?;
    if merge.status.success() {
        println!("Auto-merge policy: landed {coordinator_branch}.");
        return Ok(());
    }

    let conflicts = unmerged_paths(repo_root)?;
    if !conflicts.is_empty() {
        println!(
            "\n--- Auto-merge conflict ---\n\
             Coordinator branch: {coordinator_branch}\n\
             Conflicting paths ({}):",
            conflicts.len()
        );
        for path in &conflicts {
            println!("  {path}");
        }
        anyhow::bail!(
            "auto-merge of {coordinator_branch} stopped on conflict. \
             Resolve manually with `git -C {} status` and finish the merge.",
            repo_root.display()
        );
    }

    anyhow::bail!(
        "git merge --no-ff {coordinator_branch} failed: {}",
        String::from_utf8_lossy(&merge.stderr).trim()
    );
}

pub(crate) async fn push_current_branch(repo_root: &Path) -> anyhow::Result<()> {
    let branch = current_branch_name(repo_root).with_context(|| {
        format!(
            "cannot push review result from {} because HEAD is detached",
            repo_root.display()
        )
    })?;
    let upstream = std::process::Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"])
        .reliable_output()
        .with_context(|| format!("failed to inspect upstream for branch {branch}"))?;
    if !upstream.status.success() {
        anyhow::bail!(
            "cannot push review result for branch {branch}: no upstream is configured. \
             Configure one with `git -C {} push --set-upstream <remote> {branch}`.",
            repo_root.display()
        );
    }

    // Defence in depth: whatever route a submodule pointer bump took to this
    // branch, a submodule commit that only exists locally must not be published.
    ensure_pushed_gitlinks_published(repo_root)?;

    let push = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .arg("push")
        .output()
        .await
        .with_context(|| format!("failed to push branch {branch}"))?;
    if !push.status.success() {
        anyhow::bail!(
            "git push failed for branch {branch}: {}",
            String::from_utf8_lossy(&push.stderr).trim()
        );
    }
    println!("Push policy: pushed branch {branch}.");
    Ok(())
}

pub(crate) fn current_branch_name(repo_root: &Path) -> Option<String> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["symbolic-ref", "--quiet", "--short", "HEAD"])
        .reliable_output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let branch = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if branch.is_empty() {
        None
    } else {
        Some(branch)
    }
}

pub(crate) fn unmerged_paths(repo_root: &Path) -> anyhow::Result<Vec<String>> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["diff", "--name-only", "--diff-filter=U"])
        .reliable_output()
        .with_context(|| format!("failed to detect conflicts in {}", repo_root.display()))?;
    if !output.status.success() {
        anyhow::bail!(
            "git diff --diff-filter=U failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(ToOwned::to_owned)
        .collect())
}

/// Tree entry mode git uses for a submodule pointer (gitlink).
pub(crate) const GITLINK_TREE_MODE: &str = "160000";

/// One gitlink value that a set of commits would introduce into the
/// superproject.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GitlinkBump {
    /// Submodule directory exactly as recorded in the superproject tree.
    pub submodule_path: String,
    /// Commit the superproject tree would point at.
    pub target_sha: String,
}

/// Publication verdict for a single gitlink target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum GitlinkPublication {
    /// The object exists in the submodule clone and is reachable from at least
    /// one remote-tracking ref, so every consumer can fetch it.
    Published,
    /// The object is not in the submodule clone at all — the classic
    /// "the reviewer's VM is gone" case.
    MissingObject,
    /// The object exists locally but no remote-tracking ref contains it.
    LocalOnly,
    /// Publication could not be determined (submodule not initialized, git
    /// failure). Treated as a refusal so the guard fails closed.
    Unverifiable(String),
}

impl GitlinkPublication {
    fn is_published(&self) -> bool {
        matches!(self, Self::Published)
    }

    /// Operator-facing explanation naming the submodule clone that was probed.
    fn explain(&self, submodule_dir: &Path, sha: &str) -> String {
        let dir = submodule_dir.display();
        match self {
            Self::Published => "reachable from a remote-tracking ref".to_string(),
            Self::MissingObject => format!(
                "the commit object does not exist in the submodule clone at {dir}; \
                 it only ever existed in the workspace that created it"
            ),
            Self::LocalOnly => format!(
                "the commit exists in {dir} but is not reachable from any remote-tracking ref \
                 (`git -C {dir} rev-list --count {sha} --not --remotes` is non-zero)"
            ),
            Self::Unverifiable(reason) => {
                format!("publication could not be verified for {dir}: {reason}")
            }
        }
    }
}

/// A refused gitlink together with the context it came from (which reviewer
/// branch, or which not-yet-published commit).
pub(crate) struct GitlinkRefusal {
    origin: String,
    bump: GitlinkBump,
    verdict: GitlinkPublication,
}

/// Run a read-only git command in `repo` and return stdout, failing with the
/// command's stderr. `GIT_TERMINAL_PROMPT=0` keeps a partial/promisor clone
/// from blocking the coordinator on a credential prompt.
pub(crate) fn run_git_read(repo: &Path, args: &[&str], what: &str) -> anyhow::Result<Vec<u8>> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .reliable_output()
        .with_context(|| format!("failed to run `git {what}` in {}", repo.display()))?;
    if !output.status.success() {
        anyhow::bail!(
            "`git {what}` failed in {}: {}",
            repo.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(output.stdout)
}

/// Parse `--raw -z` diff records and return the gitlink values their
/// *destination* side introduces.
///
/// The `-z` record layout is `:<src-mode> <dst-mode> <src-sha> <dst-sha>
/// <status>\0<path>\0`, with a second path field for rename/copy statuses. NUL
/// separation is used instead of the newline form so a submodule path
/// containing a space, a quote, or a non-ASCII byte cannot be mis-parsed.
pub(crate) fn parse_raw_gitlink_bumps(raw: &[u8], what: &str) -> anyhow::Result<Vec<GitlinkBump>> {
    let text = String::from_utf8_lossy(raw);
    let mut fields = text.split('\0').filter(|field| !field.is_empty());
    let mut bumps = Vec::new();
    while let Some(info) = fields.next() {
        anyhow::ensure!(
            info.starts_with(':'),
            "unexpected `git {what}` raw record {info:?}: expected a metadata field starting with ':'"
        );
        anyhow::ensure!(
            !info.starts_with("::"),
            "unexpected combined-diff record {info:?} from `git {what}`: \
             the submodule guard needs per-parent records to attribute a gitlink change"
        );
        let meta: Vec<&str> = info[1..].split(' ').filter(|field| !field.is_empty()).collect();
        anyhow::ensure!(
            meta.len() >= 5,
            "unexpected `git {what}` raw record {info:?}: expected at least 5 metadata fields"
        );
        let (dst_mode, src_sha, dst_sha, status) = (meta[1], meta[2], meta[3], meta[4]);
        let path = fields.next().with_context(|| {
            format!("truncated `git {what}` raw record {info:?}: missing path field")
        })?;
        // Rename/copy records carry `<src-path>\0<dst-path>`; the destination
        // path is the one the resulting tree uses.
        let dst_path = if status.starts_with('R') || status.starts_with('C') {
            fields.next().with_context(|| {
                format!("truncated `git {what}` raw record {info:?}: missing destination path")
            })?
        } else {
            path
        };
        // Only a gitlink the destination tree actually carries can poison the
        // superproject: a removed submodule (all-zero destination) or an
        // unchanged pointer needs no publication check.
        if dst_mode != GITLINK_TREE_MODE || dst_sha == src_sha {
            continue;
        }
        if dst_sha.bytes().all(|byte| byte == b'0') {
            continue;
        }
        bumps.push(GitlinkBump {
            submodule_path: dst_path.to_string(),
            target_sha: dst_sha.to_string(),
        });
    }
    Ok(bumps)
}

pub(crate) fn git_merge_base(repo: &Path, first: &str, second: &str) -> Option<String> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["merge-base", first, second])
        .reliable_output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let sha = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if sha.is_empty() { None } else { Some(sha) }
}

/// Gitlink values `branch` introduces relative to `base`.
///
/// The comparison point is `git merge-base <base> <branch>` (falling back to
/// `base`) so a pointer that moved on the *base* side is never misattributed to
/// the reviewer; the push guard is what catches an unpublished gitlink that was
/// already sitting on the invoking branch.
pub(crate) fn gitlink_bumps_introduced_by_branch(
    repo: &Path,
    base: &str,
    branch: &str,
) -> anyhow::Result<Vec<GitlinkBump>> {
    let comparison_base = git_merge_base(repo, base, branch).unwrap_or_else(|| base.to_string());
    let what = format!("diff --raw {comparison_base} {branch}");
    let raw = run_git_read(
        repo,
        &[
            "diff",
            "--raw",
            "-z",
            "--no-abbrev",
            "--no-renames",
            &comparison_base,
            branch,
            "--",
        ],
        &what,
    )?;
    parse_raw_gitlink_bumps(&raw, &what)
}

/// Gitlink values `commit` introduces relative to its parents (or the empty
/// tree for a root commit). `-m` splits merge commits into per-parent diffs so
/// a pointer that arrived through either side is inspected.
pub(crate) fn gitlink_bumps_introduced_by_commit(
    repo: &Path,
    commit: &str,
) -> anyhow::Result<Vec<GitlinkBump>> {
    let what = format!("diff-tree --raw {commit}");
    let raw = run_git_read(
        repo,
        &[
            "diff-tree",
            "--raw",
            "-z",
            "-r",
            "-m",
            "--root",
            "--no-abbrev",
            "--no-renames",
            "--no-commit-id",
            commit,
            "--",
        ],
        &what,
    )?;
    parse_raw_gitlink_bumps(&raw, &what)
}

/// Commits a push would publish: everything reachable from `HEAD` that no
/// remote-tracking ref already contains.
///
/// This is deliberately not `@{u}..HEAD`: it stays correct when the upstream
/// ref has never been fetched, it covers the case where the branch is pushed to
/// a remote other than the configured upstream, and it asks the same "not on
/// any remote" question the per-submodule check asks.
pub(crate) fn commits_pending_publication(repo: &Path) -> anyhow::Result<Vec<String>> {
    let raw = run_git_read(
        repo,
        ["rev-list", "--reverse", "HEAD", "--not", "--remotes", "--"].as_slice(),
        "rev-list --reverse HEAD --not --remotes",
    )?;
    Ok(String::from_utf8_lossy(&raw)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(ToOwned::to_owned)
        .collect())
}

/// Decide whether the submodule commit a gitlink points at is fetchable by
/// anyone else. See the module-section comment above for why reachability is
/// expressed as `rev-list --count <sha> --not --remotes`.
pub(crate) fn verify_gitlink_publication(
    repo_root: &Path,
    bump: &GitlinkBump,
) -> GitlinkPublication {
    let submodule_dir = repo_root.join(&bump.submodule_path);
    // The submodule must be a repository in its own right. `rev-parse
    // --show-toplevel` is the discriminating probe: for an uninitialized
    // submodule (an empty placeholder directory inside the superproject
    // worktree) git walks UP and answers with the *superproject*, so a bare
    // `--git-dir` success would silently make every later probe inspect the
    // wrong object store. Comparing the answer with the submodule directory
    // catches that, and it still works for submodules whose real git dir lives
    // in `.git/modules/<name>` because `--show-toplevel` reports the worktree.
    match std::process::Command::new("git")
        .arg("-C")
        .arg(&submodule_dir)
        .args(["rev-parse", "--show-toplevel"])
        .env("GIT_TERMINAL_PROMPT", "0")
        .reliable_output()
    {
        Ok(output) if output.status.success() => {
            let toplevel = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
            let same_repo = match (toplevel.canonicalize(), submodule_dir.canonicalize()) {
                (Ok(found), Ok(expected)) => found == expected,
                // Fall back to a textual comparison when canonicalization fails
                // (e.g. a path we may not stat); a mismatch still refuses.
                _ => toplevel == submodule_dir,
            };
            if !same_repo {
                return GitlinkPublication::Unverifiable(format!(
                    "{} is not an initialized submodule clone (git resolves it to the repository \
                     at {}); run `git -C {} submodule update --init {}` and retry",
                    submodule_dir.display(),
                    toplevel.display(),
                    repo_root.display(),
                    bump.submodule_path
                ));
            }
        }
        Ok(_) => {
            return GitlinkPublication::Unverifiable(format!(
                "no initialized submodule clone at {}; run \
                 `git -C {} submodule update --init {}` and retry",
                submodule_dir.display(),
                repo_root.display(),
                bump.submodule_path
            ));
        }
        Err(error) => {
            return GitlinkPublication::Unverifiable(format!("failed to run git: {error}"));
        }
    }

    // Existence first, so a vanished object is reported as such instead of as
    // `fatal: bad object` from the reachability walk below.
    let commitish = format!("{}^{{commit}}", bump.target_sha);
    match std::process::Command::new("git")
        .arg("-C")
        .arg(&submodule_dir)
        .args(["cat-file", "-e", &commitish])
        .env("GIT_TERMINAL_PROMPT", "0")
        .reliable_output()
    {
        Ok(output) if output.status.success() => {}
        Ok(_) => return GitlinkPublication::MissingObject,
        Err(error) => {
            return GitlinkPublication::Unverifiable(format!(
                "failed to run git cat-file: {error}"
            ));
        }
    }

    let count = match std::process::Command::new("git")
        .arg("-C")
        .arg(&submodule_dir)
        .args([
            "rev-list",
            "--count",
            &bump.target_sha,
            "--not",
            "--remotes",
            "--",
        ])
        .env("GIT_TERMINAL_PROMPT", "0")
        .reliable_output()
    {
        Ok(output) if output.status.success() => {
            String::from_utf8_lossy(&output.stdout).trim().to_string()
        }
        Ok(output) => {
            return GitlinkPublication::Unverifiable(format!(
                "`git rev-list --count {} --not --remotes` failed: {}",
                bump.target_sha,
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        Err(error) => {
            return GitlinkPublication::Unverifiable(format!(
                "failed to run git rev-list: {error}"
            ));
        }
    };
    match count.parse::<u64>() {
        Ok(0) => GitlinkPublication::Published,
        Ok(_) => GitlinkPublication::LocalOnly,
        Err(error) => GitlinkPublication::Unverifiable(format!(
            "could not parse `git rev-list --count` output {count:?}: {error}"
        )),
    }
}

pub(crate) fn format_gitlink_refusals(repo_root: &Path, refusals: &[GitlinkRefusal]) -> String {
    refusals
        .iter()
        .map(|refusal| {
            let submodule_dir = repo_root.join(&refusal.bump.submodule_path);
            format!(
                "  - {}: submodule {} -> {}: {}",
                refusal.origin,
                refusal.bump.submodule_path,
                refusal.bump.target_sha,
                refusal.verdict.explain(&submodule_dir, &refusal.bump.target_sha)
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Merge-path guard: refuse the coordinator merge when any reviewer branch
/// would land a submodule pointer that no submodule remote can serve.
///
/// Refusal is per-run rather than per-reviewer on purpose. `merge_review_branches`
/// merges the reviewer branches sequentially into one coordinator branch and has
/// no "skip this reviewer and keep going" outcome — its only partial outcome is
/// `ReviewMergeOutcome::Conflict`, which stops the run and hands the half-built
/// merge to the operator. Dropping just the offending reviewer would produce a
/// coordinator branch that silently lacks that reviewer's fixes while the run
/// still reports success, and merging "everything but the gitlink" would land a
/// superproject whose submodule state contradicts the code that was merged.
/// Refusing before the coordinator worktree exists leaves every reviewer branch
/// (and its workspace, because the coordinator treats a merge failure as a
/// reason to keep workspaces) intact, so the operator can publish the submodule
/// commit and re-run `ah review merge <RUN_DIR>`.
pub(crate) fn ensure_reviewer_gitlinks_published(
    repo_root: &Path,
    base: &str,
    targets: &[ReviewMergeBranch],
) -> anyhow::Result<()> {
    let mut refusals: Vec<GitlinkRefusal> = Vec::new();
    for target in targets {
        for bump in gitlink_bumps_introduced_by_branch(repo_root, base, &target.task_branch)? {
            let verdict = verify_gitlink_publication(repo_root, &bump);
            if verdict.is_published() {
                continue;
            }
            refusals.push(GitlinkRefusal {
                origin: format!(
                    "reviewer {} (branch {})",
                    target.reviewer, target.task_branch
                ),
                bump,
                verdict,
            });
        }
    }
    if refusals.is_empty() {
        return Ok(());
    }
    anyhow::bail!(
        "refusing the coordinator merge: {count} submodule pointer bump(s) on reviewer branches \
         target a commit that is not published on any submodule remote:\n{details}\n\
         Merging them would record a superproject that points at a submodule commit nobody can \
         fetch, breaking `git submodule update` for every consumer. No reviewer branch was merged \
         and no coordinator branch was created; every reviewer branch is left intact.\n\
         Fix it either by (a) publishing the submodule commit from the workspace that created it \
         (`git -C <that-workspace>/<submodule> push <remote> <sha>:refs/heads/<branch>`, then \
         `git -C {repo}/<submodule> fetch <remote>`) and re-running `ah review merge <RUN_DIR>`, \
         or (b) dropping the gitlink change from the reviewer branch \
         (`git -C {repo} switch <reviewer-branch>`, `git checkout {base} -- <submodule>`, commit) \
         so the reviewer's fix stays inside the superproject.",
        count = refusals.len(),
        details = format_gitlink_refusals(repo_root, &refusals),
        repo = repo_root.display(),
    );
}

/// Push-path guard: refuse to publish the current branch while any commit it
/// would add to a remote bumps a submodule pointer to a commit that is not on a
/// submodule remote. This repeats the merge-path check by design — the gitlink
/// can also arrive through a manual merge, a pre-existing local commit, or the
/// no-branch patch-handoff path that pushes without a coordinator merge.
pub(crate) fn ensure_pushed_gitlinks_published(repo_root: &Path) -> anyhow::Result<()> {
    let pending = commits_pending_publication(repo_root)?;
    let mut inspected: BTreeSet<(String, String)> = BTreeSet::new();
    let mut refusals: Vec<GitlinkRefusal> = Vec::new();
    for commit in &pending {
        for bump in gitlink_bumps_introduced_by_commit(repo_root, commit)? {
            // The same pointer can appear in several pending commits; report it
            // once, attributed to the earliest commit that introduced it.
            if !inspected.insert((bump.submodule_path.clone(), bump.target_sha.clone())) {
                continue;
            }
            let verdict = verify_gitlink_publication(repo_root, &bump);
            if verdict.is_published() {
                continue;
            }
            refusals.push(GitlinkRefusal {
                origin: format!("commit {commit}"),
                bump,
                verdict,
            });
        }
    }
    if refusals.is_empty() {
        return Ok(());
    }
    anyhow::bail!(
        "refusing to push: {count} submodule pointer bump(s) in the commits this push would \
         publish target a commit that is not published on any submodule remote:\n{details}\n\
         A submodule commit that exists only on this machine must never leave it: the pushed \
         superproject would break `git submodule update` for every consumer. Publish the \
         submodule commit first (`git -C {repo}/<submodule> push <remote> <sha>:refs/heads/<branch>`), \
         or remove the gitlink change from the commits being pushed, then retry the push.",
        count = refusals.len(),
        details = format_gitlink_refusals(repo_root, &refusals),
        repo = repo_root.display(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_process_output::ReliableOutput;

    /// The submodule commit `treeish` records for `sub_dir`, or `None`.
    fn read_submodule_sha(
        workspace: &Path,
        treeish: &str,
        sub_dir: &str,
    ) -> anyhow::Result<Option<String>> {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(workspace)
            .args(["ls-tree", treeish, "--", sub_dir])
            .reliable_output()?;
        Ok(String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| {
                let mut fields = line.split_whitespace();
                match (fields.next(), fields.next(), fields.next()) {
                    (Some("160000"), Some("commit"), Some(sha)) => Some(sha.to_string()),
                    _ => None,
                }
            })
            .next())
    }
    use super::super::test_support::*;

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

    /// Helper: initialize a tiny git repo with one commit and return its
    /// HEAD sha.
    fn init_one_commit_repo(repo: &Path) -> String {
        fs::create_dir_all(repo).expect("repo dir");
        run_git_sync(repo, &["init", "-q", "-b", "main"]);
        run_git_sync(
            repo,
            &["config", "user.email", "fix-without-commit@example.invalid"],
        );
        run_git_sync(repo, &["config", "user.name", "Fix Without Commit"]);
        fs::write(repo.join("tracked.txt"), "base\n").expect("write base");
        run_git_sync(repo, &["add", "tracked.txt"]);
        run_git_sync(repo, &["commit", "-qm", "initial"]);
        let head = std::process::Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(repo)
            .reliable_output()
            .expect("rev-parse");
        assert!(head.status.success());
        String::from_utf8_lossy(&head.stdout).trim().to_string()
    }

    fn init_bare_remote(remote: &Path) {
        let output = std::process::Command::new("git")
            .args(["init", "--bare", "-q"])
            .arg(remote)
            .reliable_output()
            .expect("init bare remote");
        assert!(
            output.status.success(),
            "git init --bare failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn rev_parse_sync(repo: &Path, rev: &str) -> String {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(["rev-parse", rev])
            .reliable_output()
            .expect("rev-parse");
        assert!(
            output.status.success(),
            "git rev-parse {rev} in {} failed: {}",
            repo.display(),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    fn create_reviewer_branch(repo: &Path, base: &str, branch: &str, path: &str, body: &str) {
        run_git_sync(repo, &["switch", "-C", branch, base]);
        fs::write(repo.join(path), body).expect("write reviewer file");
        run_git_sync(repo, &["add", path]);
        run_git_sync(
            repo,
            &["commit", "-qm", &format!("review({branch}): edit {path}")],
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn merge_review_branches_succeeds_for_non_overlapping_edits() {
        let temp = tempfile::tempdir().expect("temp dir");
        let repo = temp.path().join("repo");
        let base = init_one_commit_repo(&repo);

        create_reviewer_branch(&repo, &base, "ah-review-a-001", "fix-a.txt", "alpha\n");
        create_reviewer_branch(&repo, &base, "ah-review-b-002", "fix-b.txt", "beta\n");
        create_reviewer_branch(&repo, &base, "ah-review-c-003", "fix-c.txt", "gamma\n");

        // Park the repo back on main so the coordinator branch is the
        // only thing checked out post-merge.
        run_git_sync(&repo, &["switch", "main"]);

        let targets = vec![
            ReviewMergeBranch {
                reviewer: "a".to_string(),
                task_branch: "ah-review-a-001".to_string(),
            },
            ReviewMergeBranch {
                reviewer: "b".to_string(),
                task_branch: "ah-review-b-002".to_string(),
            },
            ReviewMergeBranch {
                reviewer: "c".to_string(),
                task_branch: "ah-review-c-003".to_string(),
            },
        ];

        let outcome = merge_review_branches(
            &repo,
            "ah-review/run-XYZ",
            &base,
            &targets,
            CoordinatorBranchMode::ManualHandoff,
            None,
        )
        .await
        .expect("merge must succeed for non-overlapping edits");

        match outcome {
            ReviewMergeOutcome::Success {
                branch,
                head_commit,
                merged,
                ..
            } => {
                assert_eq!(branch, "ah-review/run-XYZ");
                assert!(head_commit.is_some(), "head_commit must be recorded");
                assert_eq!(merged.len(), 3);
            }
            other => panic!("expected Success, got {other:?}"),
        }

        // Every reviewer branch tip must be an ancestor of the
        // coordinator branch HEAD.
        for branch in ["ah-review-a-001", "ah-review-b-002", "ah-review-c-003"] {
            let is_ancestor = std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(["merge-base", "--is-ancestor", branch, "ah-review/run-XYZ"])
                .status()
                .expect("merge-base --is-ancestor");
            assert!(
                is_ancestor.success(),
                "branch {branch} must be an ancestor of ah-review/run-XYZ"
            );
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn merge_review_branches_stops_and_preserves_state_on_conflict() {
        let temp = tempfile::tempdir().expect("temp dir");
        let repo = temp.path().join("repo");
        let base = init_one_commit_repo(&repo);

        // Two reviewers edit the SAME file → guaranteed conflict on the
        // second merge.
        create_reviewer_branch(&repo, &base, "ah-review-x-001", "tracked.txt", "x-edit\n");
        create_reviewer_branch(&repo, &base, "ah-review-y-002", "tracked.txt", "y-edit\n");
        run_git_sync(&repo, &["switch", "main"]);

        let targets = vec![
            ReviewMergeBranch {
                reviewer: "x".to_string(),
                task_branch: "ah-review-x-001".to_string(),
            },
            ReviewMergeBranch {
                reviewer: "y".to_string(),
                task_branch: "ah-review-y-002".to_string(),
            },
        ];

        let outcome = merge_review_branches(
            &repo,
            "ah-review/run-CONFLICT",
            &base,
            &targets,
            CoordinatorBranchMode::ManualHandoff,
            None,
        )
        .await
        .expect("the function returns Ok(Conflict) on a real conflict");

        match outcome {
            ReviewMergeOutcome::Conflict {
                branch,
                worktree,
                merged,
                conflicted_with,
                conflicts,
            } => {
                assert_eq!(branch, "ah-review/run-CONFLICT");
                assert_eq!(merged, vec!["ah-review-x-001".to_string()]);
                assert_eq!(conflicted_with, "ah-review-y-002");
                assert!(
                    conflicts.iter().any(|p| p == "tracked.txt"),
                    "tracked.txt must appear in the conflict list: {conflicts:?}"
                );

                let merge_head_output = std::process::Command::new("git")
                    .arg("-C")
                    .arg(&worktree)
                    .args(["rev-parse", "--git-path", "MERGE_HEAD"])
                    .reliable_output()
                    .expect("rev-parse MERGE_HEAD path");
                assert!(merge_head_output.status.success());
                let merge_head = PathBuf::from(
                    String::from_utf8_lossy(&merge_head_output.stdout).trim().to_string(),
                );
                assert!(
                    merge_head.exists(),
                    ".git/MERGE_HEAD must exist in the coordinator worktree: looked at {}",
                    merge_head.display()
                );
            }
            other => panic!("expected Conflict, got {other:?}"),
        }

        // The user's checkout stays on its original branch; conflict
        // resolution happens in the dedicated coordinator worktree.
        let branch = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["rev-parse", "--abbrev-ref", "HEAD"])
            .reliable_output()
            .expect("rev-parse abbrev-ref");
        assert!(branch.status.success());
        let current = String::from_utf8_lossy(&branch.stdout).trim().to_string();
        assert_eq!(current, "main");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn merge_review_branches_from_manifest_reads_run_dir() {
        let temp = tempfile::tempdir().expect("temp dir");
        let repo = temp.path().join("repo");
        let base = init_one_commit_repo(&repo);
        create_reviewer_branch(&repo, &base, "ah-review-m-001", "fix-m.txt", "manifest\n");
        run_git_sync(&repo, &["switch", "main"]);

        let run_dir = temp.path().join("run-MAN");
        fs::create_dir_all(&run_dir).expect("run dir");
        let manifest = serde_json::json!([
            {
                "reviewer": "m",
                "workspace": repo,
                "cleanupToken": null,
                "workingCopy": "worktree",
                "provider": "git",
                "taskBranch": "ah-review-m-001",
                "baseCommit": base,
                "promptFile": run_dir.join("m.prompt.md"),
                "promptArchiveFile": run_dir.join("m.prompt.md"),
                "reportFile": run_dir.join("m.json"),
                "reportArchiveFile": run_dir.join("m.json"),
                "statusFile": run_dir.join("m.status"),
            }
        ]);
        fs::write(
            run_dir.join("parallel-reviewers.json"),
            serde_json::to_string_pretty(&manifest).expect("manifest"),
        )
        .expect("write manifest");

        let outcome = merge_review_branches_from_targets(
            &repo,
            &run_dir,
            &read_review_manifest(&run_dir).expect("manifest"),
            ReviewMergePolicy::Manual,
            None,
        )
        .await
        .expect("manifest merge must succeed");
        match outcome {
            ReviewMergeOutcome::Success { branch, merged, .. } => {
                assert_eq!(branch, "ah-review/run-MAN");
                assert_eq!(merged, vec!["ah-review-m-001".to_string()]);
            }
            other => panic!("expected Success, got {other:?}"),
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn merge_review_branches_is_noop_when_no_task_branches_recorded() {
        let temp = tempfile::tempdir().expect("temp dir");
        let repo = temp.path().join("repo");
        let _base = init_one_commit_repo(&repo);

        let outcome = merge_review_branches(
            &repo,
            "ah-review/empty",
            &_base,
            &[],
            CoordinatorBranchMode::ManualHandoff,
            None,
        )
        .await
        .expect("empty target list must not error");
        // The function with no targets just creates the branch — but we
        // expose the no-target signal at the manifest layer. Here we
        // verify it succeeds with merged=empty.
        match outcome {
            ReviewMergeOutcome::Success { merged, .. } => assert!(merged.is_empty()),
            other => panic!("expected Success with empty merged list, got {other:?}"),
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn merge_review_branches_restores_original_branch_on_success() {
        // Bug G: pre-fix, `merge_review_branches` did `git switch -C
        // ah-review/<run-id>` and never switched back, leaving the user's
        // checkout on the coordinator branch they never asked for.
        // Observed during the 2026-05-30 platform security campaign — even
        // when all reviewers failed and produced no commits, the user's
        // checkout was on `ah-review/<run-id>` afterward.
        let temp = tempfile::tempdir().expect("temp dir");
        let repo = temp.path().join("repo");
        let base = init_one_commit_repo(&repo);

        // The user is on a feature branch, not main.
        run_git_sync(&repo, &["switch", "-C", "feature/my-work", &base]);

        create_reviewer_branch(&repo, &base, "ah-review-r1", "fix-1.txt", "one\n");
        create_reviewer_branch(&repo, &base, "ah-review-r2", "fix-2.txt", "two\n");
        run_git_sync(&repo, &["switch", "feature/my-work"]);

        let targets = vec![
            ReviewMergeBranch {
                reviewer: "r1".to_string(),
                task_branch: "ah-review-r1".to_string(),
            },
            ReviewMergeBranch {
                reviewer: "r2".to_string(),
                task_branch: "ah-review-r2".to_string(),
            },
        ];

        let _outcome = merge_review_branches(
            &repo,
            "ah-review/run-RESTORE",
            &base,
            &targets,
            CoordinatorBranchMode::ManualHandoff,
            None,
        )
        .await
        .expect("merge must succeed");

        // After the merge, the user must be back on their original branch.
        let head_branch = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["rev-parse", "--abbrev-ref", "HEAD"])
            .reliable_output()
            .expect("rev-parse --abbrev-ref HEAD");
        assert!(head_branch.status.success());
        let current = String::from_utf8_lossy(&head_branch.stdout).trim().to_string();
        assert_eq!(
            current, "feature/my-work",
            "user's branch must be restored after a successful coordinator merge"
        );

        // And the coordinator branch must still exist with its merge work.
        let coord_exists = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["rev-parse", "--verify", "ah-review/run-RESTORE"])
            .status()
            .expect("rev-parse --verify");
        assert!(
            coord_exists.success(),
            "coordinator branch must still exist for the user to merge later"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn merge_review_branches_succeeds_with_dirty_caller_checkout() {
        let temp = tempfile::tempdir().expect("temp dir");
        let repo = temp.path().join("repo");
        let base = init_one_commit_repo(&repo);

        create_reviewer_branch(&repo, &base, "ah-review-dirty-r1", "fix.txt", "fix\n");
        run_git_sync(&repo, &["switch", "main"]);
        fs::write(repo.join("tracked.txt"), "dirty caller edit\n").expect("dirty tracked file");

        let targets = vec![ReviewMergeBranch {
            reviewer: "dirty".to_string(),
            task_branch: "ah-review-dirty-r1".to_string(),
        }];
        let outcome = merge_review_branches(
            &repo,
            "ah-review/run-DIRTY",
            &base,
            &targets,
            CoordinatorBranchMode::ManualHandoff,
            None,
        )
        .await
        .expect("coordinator merge must not require a clean caller checkout");

        match outcome {
            ReviewMergeOutcome::Success { branch, merged, .. } => {
                assert_eq!(branch, "ah-review/run-DIRTY");
                assert_eq!(merged, vec!["ah-review-dirty-r1".to_string()]);
            }
            other => panic!("expected Success, got {other:?}"),
        }

        let current = current_branch_name(&repo).expect("current branch");
        assert_eq!(current, "main");
        assert_eq!(
            fs::read_to_string(repo.join("tracked.txt")).expect("dirty file"),
            "dirty caller edit\n",
            "coordinator merge must not overwrite caller worktree edits"
        );
        let is_ancestor = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args([
                "merge-base",
                "--is-ancestor",
                "ah-review-dirty-r1",
                "ah-review/run-DIRTY",
            ])
            .status()
            .expect("merge-base --is-ancestor");
        assert!(
            is_ancestor.success(),
            "reviewer branch must be merged into coordinator branch"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn merge_review_branches_restores_original_branch_when_targets_empty() {
        // Even with no reviewer task branches (e.g. every reviewer failed
        // before producing commits), the user's checkout must not be
        // hijacked onto the coordinator branch.
        let temp = tempfile::tempdir().expect("temp dir");
        let repo = temp.path().join("repo");
        let base = init_one_commit_repo(&repo);
        run_git_sync(&repo, &["switch", "-C", "security-review", &base]);

        let _outcome = merge_review_branches(
            &repo,
            "ah-review/empty-restore",
            &base,
            &[],
            CoordinatorBranchMode::ManualHandoff,
            None,
        )
        .await
        .expect("empty target list must not error");

        let head_branch = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["rev-parse", "--abbrev-ref", "HEAD"])
            .reliable_output()
            .expect("rev-parse --abbrev-ref HEAD");
        let current = String::from_utf8_lossy(&head_branch.stdout).trim().to_string();
        assert_eq!(
            current, "security-review",
            "user's branch must be restored even when no reviewer commits exist"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn auto_merge_policy_lands_coordinator_branch_on_original_branch() {
        let temp = tempfile::tempdir().expect("temp dir");
        let repo = temp.path().join("repo");
        let base = init_one_commit_repo(&repo);
        run_git_sync(&repo, &["switch", "-C", "feature/auto-land", &base]);
        let original_head = capture_original_head(&repo);

        create_reviewer_branch(
            &repo,
            &base,
            "ah-review-auto-r1",
            "auto-fix.txt",
            "landed\n",
        );
        run_git_sync(&repo, &["switch", "feature/auto-land"]);

        let targets = vec![ReviewMergeBranch {
            reviewer: "r1".to_string(),
            task_branch: "ah-review-auto-r1".to_string(),
        }];
        let outcome = merge_review_branches(
            &repo,
            "ah-review/run-AUTO-LAND",
            &base,
            &targets,
            CoordinatorBranchMode::AutoLanding,
            None,
        )
        .await
        .expect("coordinator merge must succeed");
        let merge_result = Ok(outcome);

        apply_review_completion_policy(
            &repo,
            &merge_result,
            original_head.as_ref(),
            None,
            ReviewMergePolicy::OnPass,
            ReviewPushPolicy::Never,
        )
        .await
        .expect("auto merge policy must land coordinator branch");

        let current = current_branch_name(&repo).expect("current branch");
        assert_eq!(current, "feature/auto-land");
        assert_eq!(
            fs::read_to_string(repo.join("auto-fix.txt")).expect("auto fix file"),
            "landed\n"
        );
        let is_ancestor = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args([
                "merge-base",
                "--is-ancestor",
                "ah-review/run-AUTO-LAND",
                "feature/auto-land",
            ])
            .status()
            .expect("merge-base --is-ancestor");
        assert!(
            is_ancestor.success(),
            "landed branch must contain the coordinator branch"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn auto_merge_policy_treats_no_reviewer_branches_as_noop() {
        let temp = tempfile::tempdir().expect("temp dir");
        let repo = temp.path().join("repo");
        let _base = init_one_commit_repo(&repo);
        run_git_sync(&repo, &["switch", "-C", "feature/clean-review"]);
        let original_head = capture_original_head(&repo);
        let review_start_head = read_workspace_head(&repo);
        let merge_result = Ok(ReviewMergeOutcome::NothingToMerge);

        apply_review_completion_policy(
            &repo,
            &merge_result,
            original_head.as_ref(),
            review_start_head.as_deref(),
            ReviewMergePolicy::OnPass,
            ReviewPushPolicy::OnPass,
        )
        .await
        .expect("clean review with no reviewer branches should be a successful no-op");

        let current = current_branch_name(&repo).expect("current branch");
        assert_eq!(current, "feature/clean-review");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn push_policy_pushes_no_branch_remote_patch_handoff_commit() {
        let log_path = write_test_log(
            "push-policy-no-branch-remote-patch-handoff",
            "verifies --push-policy on-pass pushes host commits created by VM/devcontainer patch handoff\n",
        );
        let temp = tempfile::tempdir().expect("temp dir");
        let repo = temp.path().join("repo");
        let remote = temp.path().join("remote.git");
        let base = init_one_commit_repo(&repo);
        init_bare_remote(&remote);

        run_git_sync(
            &repo,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        );
        run_git_sync(&repo, &["switch", "-C", "feature/patch-handoff", &base]);
        run_git_sync(&repo, &["push", "-u", "origin", "feature/patch-handoff"]);
        let review_start_head = read_workspace_head(&repo);

        fs::write(repo.join("tracked.txt"), "remote handoff fix\n").expect("write handoff fix");
        run_git_sync(&repo, &["add", "tracked.txt"]);
        run_git_sync(
            &repo,
            &[
                "commit",
                "-qm",
                "review(security-lifecycle): apply handoff fix",
            ],
        );
        let original_head = capture_original_head(&repo);
        let merge_result = Ok(ReviewMergeOutcome::NothingToMerge);

        apply_review_completion_policy(
            &repo,
            &merge_result,
            original_head.as_ref(),
            review_start_head.as_deref(),
            ReviewMergePolicy::OnPass,
            ReviewPushPolicy::OnPass,
        )
        .await
        .expect("push policy must push no-branch patch handoff commits");

        let local_head = rev_parse_sync(&repo, "feature/patch-handoff");
        let remote_head = rev_parse_sync(&remote, "refs/heads/feature/patch-handoff");
        assert_eq!(
            local_head,
            remote_head,
            "remote branch should include the no-branch patch handoff commit; {}",
            log_failure_hint(&log_path)
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn push_policy_does_not_push_clean_no_branch_review_with_preexisting_ahead_commit() {
        let log_path = write_test_log(
            "push-policy-clean-no-branch-preexisting-ahead",
            "verifies a clean no-branch review does not push commits that existed before reviewers ran\n",
        );
        let temp = tempfile::tempdir().expect("temp dir");
        let repo = temp.path().join("repo");
        let remote = temp.path().join("remote.git");
        let base = init_one_commit_repo(&repo);
        init_bare_remote(&remote);

        run_git_sync(
            &repo,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        );
        run_git_sync(&repo, &["switch", "-C", "feature/preexisting", &base]);
        run_git_sync(&repo, &["push", "-u", "origin", "feature/preexisting"]);
        fs::write(repo.join("preexisting.txt"), "local work before review\n")
            .expect("write preexisting local work");
        run_git_sync(&repo, &["add", "preexisting.txt"]);
        run_git_sync(
            &repo,
            &["commit", "-qm", "fix(cli): preexisting local work"],
        );

        let review_start_head = read_workspace_head(&repo);
        let original_head = capture_original_head(&repo);
        let merge_result = Ok(ReviewMergeOutcome::NothingToMerge);

        apply_review_completion_policy(
            &repo,
            &merge_result,
            original_head.as_ref(),
            review_start_head.as_deref(),
            ReviewMergePolicy::OnPass,
            ReviewPushPolicy::OnPass,
        )
        .await
        .expect("clean no-branch review should not push preexisting local commits");

        let remote_head = rev_parse_sync(&remote, "refs/heads/feature/preexisting");
        assert_eq!(
            remote_head,
            base,
            "remote branch should stay at the pre-review upstream commit; {}",
            log_failure_hint(&log_path)
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn push_policy_pushes_after_auto_merge_to_configured_upstream() {
        let temp = tempfile::tempdir().expect("temp dir");
        let repo = temp.path().join("repo");
        let remote = temp.path().join("remote.git");
        let base = init_one_commit_repo(&repo);
        let init_remote = std::process::Command::new("git")
            .args(["init", "--bare", "-q"])
            .arg(&remote)
            .reliable_output()
            .expect("init bare remote");
        assert!(
            init_remote.status.success(),
            "git init --bare failed: {}",
            String::from_utf8_lossy(&init_remote.stderr)
        );

        run_git_sync(
            &repo,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        );
        run_git_sync(&repo, &["switch", "-C", "feature/auto-push", &base]);
        run_git_sync(&repo, &["push", "-u", "origin", "feature/auto-push"]);
        let original_head = capture_original_head(&repo);

        create_reviewer_branch(
            &repo,
            &base,
            "ah-review-auto-push-r1",
            "push-fix.txt",
            "pushed\n",
        );
        run_git_sync(&repo, &["switch", "feature/auto-push"]);

        let targets = vec![ReviewMergeBranch {
            reviewer: "r1".to_string(),
            task_branch: "ah-review-auto-push-r1".to_string(),
        }];
        let outcome = merge_review_branches(
            &repo,
            "ah-review/run-AUTO-PUSH",
            &base,
            &targets,
            CoordinatorBranchMode::AutoLanding,
            None,
        )
        .await
        .expect("coordinator merge must succeed");
        let merge_result = Ok(outcome);

        apply_review_completion_policy(
            &repo,
            &merge_result,
            original_head.as_ref(),
            None,
            ReviewMergePolicy::OnPass,
            ReviewPushPolicy::OnPass,
        )
        .await
        .expect("push policy must push to the configured upstream");

        let local_head = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["rev-parse", "feature/auto-push"])
            .reliable_output()
            .expect("local rev-parse");
        assert!(local_head.status.success());
        let remote_head = std::process::Command::new("git")
            .arg("-C")
            .arg(&remote)
            .args(["rev-parse", "refs/heads/feature/auto-push"])
            .reliable_output()
            .expect("remote rev-parse");
        assert!(remote_head.status.success());
        assert_eq!(
            String::from_utf8_lossy(&local_head.stdout).trim(),
            String::from_utf8_lossy(&remote_head.stdout).trim(),
            "remote branch should match local auto-merged branch"
        );
    }

    struct SubmoduleGitlinkFixture {
        /// Kept alive so the fixture's directories outlive the test body.
        _temp: tempfile::TempDir,
        /// Superproject working copy (the coordinator's repo root).
        repo: PathBuf,
        /// The submodule clone checked out inside the superproject.
        submodule: PathBuf,
        /// Bare remote backing the submodule.
        submodule_remote: PathBuf,
        /// Bare remote backing the superproject (push-path tests).
        superproject_remote: PathBuf,
        /// Superproject commit every reviewer branch starts from.
        base: String,
    }

    /// Build a superproject whose `sub` directory is a real submodule with its
    /// own bare remote. The submodule's initial commit is pushed and fetched
    /// back, so `refs/remotes/origin/main` genuinely contains it.
    ///
    /// The gitlink is recorded with `git update-index --cacheinfo` rather than
    /// `git submodule add` so the fixture does not depend on
    /// `protocol.file.allow`, which modern git refuses for `file://` submodules.
    fn init_superproject_with_submodule() -> SubmoduleGitlinkFixture {
        let temp = tempfile::tempdir().expect("temp dir");
        let root = temp.path().to_path_buf();
        let submodule_remote = root.join("sub-remote.git");
        let superproject_remote = root.join("super-remote.git");
        init_bare_remote(&submodule_remote);
        init_bare_remote(&superproject_remote);

        let repo = root.join("repo");
        init_one_commit_repo(&repo);

        let submodule = repo.join("sub");
        fs::create_dir_all(&submodule).expect("submodule dir");
        run_git_sync(&submodule, &["init", "-q", "-b", "main"]);
        run_git_sync(
            &submodule,
            &["config", "user.email", "submodule@example.invalid"],
        );
        run_git_sync(&submodule, &["config", "user.name", "Submodule Author"]);
        fs::write(submodule.join("sub.txt"), "submodule base\n").expect("write submodule base");
        run_git_sync(&submodule, &["add", "sub.txt"]);
        run_git_sync(&submodule, &["commit", "-qm", "submodule base"]);
        run_git_sync(
            &submodule,
            &[
                "remote",
                "add",
                "origin",
                submodule_remote.to_str().expect("submodule remote path"),
            ],
        );
        run_git_sync(&submodule, &["push", "-q", "-u", "origin", "main"]);
        run_git_sync(&submodule, &["fetch", "-q", "origin"]);
        let published_sub_sha = rev_parse_sync(&submodule, "HEAD");

        // Written by `git config`, which escapes the value as the config
        // syntax requires: a Windows path's backslashes written raw are
        // escape sequences git refuses ("bad config line").
        for (key, value) in [
            ("submodule.sub.path", "sub"),
            (
                "submodule.sub.url",
                submodule_remote.to_str().expect("submodule remote path"),
            ),
        ] {
            run_git_sync(&repo, &["config", "--file", ".gitmodules", key, value]);
        }
        run_git_sync(&repo, &["add", ".gitmodules"]);
        record_gitlink(&repo, &published_sub_sha);
        run_git_sync(&repo, &["commit", "-qm", "add sub submodule"]);
        let base = rev_parse_sync(&repo, "HEAD");
        run_git_sync(
            &repo,
            &[
                "remote",
                "add",
                "origin",
                superproject_remote.to_str().expect("superproject remote path"),
            ],
        );
        run_git_sync(&repo, &["push", "-q", "-u", "origin", "main"]);

        SubmoduleGitlinkFixture {
            _temp: temp,
            repo,
            submodule,
            submodule_remote,
            superproject_remote,
            base,
        }
    }

    /// Stage the superproject gitlink for `sub` at `sub_sha`. git deliberately
    /// does not require the object to exist locally — that is precisely the hole
    /// the guard closes.
    fn record_gitlink(repo: &Path, sub_sha: &str) {
        run_git_sync(
            repo,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("160000,{sub_sha},sub"),
            ],
        );
    }

    /// Commit inside the submodule clone without pushing: the resulting commit
    /// exists only on this machine.
    fn commit_in_submodule(submodule: &Path, file: &str, body: &str) -> String {
        fs::write(submodule.join(file), body).expect("write submodule file");
        run_git_sync(submodule, &["add", file]);
        run_git_sync(
            submodule,
            &["commit", "-qm", &format!("submodule: edit {file}")],
        );
        rev_parse_sync(submodule, "HEAD")
    }

    /// Create a reviewer branch whose only change is a gitlink bump to
    /// `sub_sha`, then park the superproject back on `main`.
    fn create_gitlink_bump_branch(
        repo: &Path,
        base: &str,
        branch: &str,
        reviewer: &str,
        sub_sha: &str,
    ) {
        run_git_sync(repo, &["switch", "-q", "-C", branch, base]);
        record_gitlink(repo, sub_sha);
        run_git_sync(
            repo,
            &[
                "commit",
                "-qm",
                &format!("review({reviewer}): bump sub gitlink"),
            ],
        );
        run_git_sync(repo, &["switch", "-q", "main"]);
    }

    fn branch_exists(repo: &Path, branch: &str) -> bool {
        std::process::Command::new("git")
            .arg("-C")
            .arg(repo)
            .args([
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("refs/heads/{branch}"),
            ])
            .reliable_output()
            .expect("rev-parse --verify")
            .status
            .success()
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn coordinator_merge_refuses_unpublished_submodule_gitlink() {
        let log_path = write_test_log(
            "coordinator-merge-unpublished-submodule-gitlink",
            "verifies the coordinator refuses to merge a reviewer branch whose gitlink bump \
             targets a submodule commit that no remote-tracking ref contains\n",
        );
        let fixture = init_superproject_with_submodule();
        // The reviewer's submodule fix exists only in this clone.
        let local_only_sha = commit_in_submodule(&fixture.submodule, "fix.txt", "vm-only fix\n");
        create_gitlink_bump_branch(
            &fixture.repo,
            &fixture.base,
            "ah-review-idioms-1",
            "idioms",
            &local_only_sha,
        );

        let targets = vec![ReviewMergeBranch {
            reviewer: "idioms".to_string(),
            task_branch: "ah-review-idioms-1".to_string(),
        }];
        let error = merge_review_branches(
            &fixture.repo,
            "ah-review/run-GITLINK-LOCAL",
            &fixture.base,
            &targets,
            CoordinatorBranchMode::AutoLanding,
            None,
        )
        .await
        .expect_err("coordinator merge must refuse an unpublished gitlink bump");
        let message = format!("{error:#}");

        let hint = log_failure_hint(&log_path);
        assert!(
            message.contains("refusing the coordinator merge"),
            "refusal must be explicit; got: {message}; {hint}"
        );
        assert!(
            message.contains("reviewer idioms (branch ah-review-idioms-1)"),
            "refusal must name the reviewer and its branch; got: {message}; {hint}"
        );
        assert!(
            message.contains(&format!("submodule sub -> {local_only_sha}")),
            "refusal must name the submodule and the sha; got: {message}; {hint}"
        );
        assert!(
            message.contains("not reachable from any remote-tracking ref"),
            "refusal must state why the commit is unpublished; got: {message}; {hint}"
        );
        assert!(
            message.contains("push <remote> <sha>:refs/heads/<branch>")
                && message.contains("dropping the gitlink change"),
            "refusal must tell the operator what to do; got: {message}; {hint}"
        );

        assert_eq!(
            current_branch_name(&fixture.repo).expect("current branch"),
            "main",
            "the invoking checkout must be untouched; {hint}"
        );
        assert_eq!(
            rev_parse_sync(&fixture.repo, "main"),
            fixture.base,
            "the invoking branch must not advance on a refusal; {hint}"
        );
        assert!(
            !branch_exists(&fixture.repo, "ah-review/run-GITLINK-LOCAL"),
            "no coordinator branch may be created on a refusal; {hint}"
        );
        assert!(
            !coordinator_worktree_path(&fixture.repo, "ah-review/run-GITLINK-LOCAL").exists(),
            "no coordinator worktree may be created on a refusal; {hint}"
        );
        assert!(
            branch_exists(&fixture.repo, "ah-review-idioms-1"),
            "the reviewer branch must survive so the operator can publish and retry; {hint}"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn coordinator_merge_refuses_missing_submodule_gitlink_object() {
        let log_path = write_test_log(
            "coordinator-merge-missing-submodule-gitlink-object",
            "verifies the coordinator refuses a gitlink bump whose submodule commit object is \
             absent from the superproject's submodule clone (the reviewer workspace is gone)\n",
        );
        let fixture = init_superproject_with_submodule();

        // Simulate the reviewer's VM: a separate clone of the submodule, whose
        // commit is discarded together with the workspace.
        let vm_clone = fixture.repo.parent().expect("repo parent").join("reviewer-vm-sub");
        let clone = std::process::Command::new("git")
            .args(["clone", "-q"])
            .arg(&fixture.submodule_remote)
            .arg(&vm_clone)
            .reliable_output()
            .expect("clone submodule remote");
        assert!(
            clone.status.success(),
            "clone failed: {}; {}",
            String::from_utf8_lossy(&clone.stderr),
            log_failure_hint(&log_path)
        );
        run_git_sync(&vm_clone, &["config", "user.email", "vm@example.invalid"]);
        run_git_sync(&vm_clone, &["config", "user.name", "VM Reviewer"]);
        let vanished_sha = commit_in_submodule(&vm_clone, "vm.txt", "fix made inside the VM\n");
        fs::remove_dir_all(&vm_clone).expect("discard the reviewer VM clone");

        create_gitlink_bump_branch(
            &fixture.repo,
            &fixture.base,
            "ah-review-test-integrity-2",
            "test-integrity",
            &vanished_sha,
        );

        let targets = vec![ReviewMergeBranch {
            reviewer: "test-integrity".to_string(),
            task_branch: "ah-review-test-integrity-2".to_string(),
        }];
        let error = merge_review_branches(
            &fixture.repo,
            "ah-review/run-GITLINK-MISSING",
            &fixture.base,
            &targets,
            CoordinatorBranchMode::AutoLanding,
            None,
        )
        .await
        .expect_err("coordinator merge must refuse a gitlink whose object is missing");
        let message = format!("{error:#}");
        let hint = log_failure_hint(&log_path);

        assert!(
            message.contains("refusing the coordinator merge")
                && message.contains("reviewer test-integrity (branch ah-review-test-integrity-2)")
                && message.contains(&format!("submodule sub -> {vanished_sha}")),
            "refusal must name the reviewer, submodule and sha; got: {message}; {hint}"
        );
        assert!(
            message.contains("does not exist in the submodule clone"),
            "refusal must distinguish a missing object from an unpushed one; got: {message}; {hint}"
        );
        assert_eq!(
            rev_parse_sync(&fixture.repo, "main"),
            fixture.base,
            "the invoking branch must not advance on a refusal; {hint}"
        );
        assert!(
            !branch_exists(&fixture.repo, "ah-review/run-GITLINK-MISSING"),
            "no coordinator branch may be created on a refusal; {hint}"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn coordinator_merge_refuses_submodule_gitlink_without_initialized_clone() {
        let log_path = write_test_log(
            "coordinator-merge-uninitialized-submodule-gitlink",
            "verifies the guard fails closed when the submodule is only an empty placeholder \
             directory, where `git -C <sub>` would otherwise resolve to the superproject\n",
        );
        let fixture = init_superproject_with_submodule();
        let local_only_sha = commit_in_submodule(&fixture.submodule, "fix.txt", "vm-only fix\n");
        create_gitlink_bump_branch(
            &fixture.repo,
            &fixture.base,
            "ah-review-idioms-5",
            "idioms",
            &local_only_sha,
        );
        // Leave the placeholder directory behind, as an uninitialized submodule
        // does: `git -C sub rev-parse --git-dir` then answers for the
        // superproject instead of failing.
        fs::remove_dir_all(&fixture.submodule).expect("remove submodule clone");
        fs::create_dir_all(&fixture.submodule).expect("recreate placeholder dir");

        let targets = vec![ReviewMergeBranch {
            reviewer: "idioms".to_string(),
            task_branch: "ah-review-idioms-5".to_string(),
        }];
        let error = merge_review_branches(
            &fixture.repo,
            "ah-review/run-GITLINK-UNINITIALIZED",
            &fixture.base,
            &targets,
            CoordinatorBranchMode::AutoLanding,
            None,
        )
        .await
        .expect_err("an unverifiable gitlink must refuse rather than merge");
        let message = format!("{error:#}");
        let hint = log_failure_hint(&log_path);

        assert!(
            message.contains("refusing the coordinator merge")
                && message.contains(&format!("submodule sub -> {local_only_sha}")),
            "refusal must name the submodule and the sha; got: {message}; {hint}"
        );
        assert!(
            message.contains("not an initialized submodule clone"),
            "refusal must say the submodule could not be inspected; got: {message}; {hint}"
        );
        assert!(
            !branch_exists(&fixture.repo, "ah-review/run-GITLINK-UNINITIALIZED"),
            "no coordinator branch may be created on a refusal; {hint}"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn coordinator_merge_accepts_published_submodule_gitlink() {
        let log_path = write_test_log(
            "coordinator-merge-published-submodule-gitlink",
            "verifies a gitlink bump whose submodule commit is on a remote-tracking ref merges \
             normally (control against over-refusal)\n",
        );
        let fixture = init_superproject_with_submodule();
        let published_sha = commit_in_submodule(&fixture.submodule, "shared.txt", "shared fix\n");
        // Publish the submodule commit exactly as the operator would, then fetch
        // so the superproject's submodule clone has a remote-tracking ref for it.
        run_git_sync(
            &fixture.submodule,
            &["push", "-q", "origin", "HEAD:refs/heads/main"],
        );
        run_git_sync(&fixture.submodule, &["fetch", "-q", "origin"]);
        create_gitlink_bump_branch(
            &fixture.repo,
            &fixture.base,
            "ah-review-idioms-3",
            "idioms",
            &published_sha,
        );

        let targets = vec![ReviewMergeBranch {
            reviewer: "idioms".to_string(),
            task_branch: "ah-review-idioms-3".to_string(),
        }];
        let outcome = merge_review_branches(
            &fixture.repo,
            "ah-review/run-GITLINK-PUBLISHED",
            &fixture.base,
            &targets,
            CoordinatorBranchMode::AutoLanding,
            None,
        )
        .await
        .expect("a published gitlink bump must merge");
        let hint = log_failure_hint(&log_path);

        assert!(
            matches!(outcome, ReviewMergeOutcome::Success { .. }),
            "expected a successful coordinator merge, got {outcome:?}; {hint}"
        );
        let merged_gitlink =
            read_submodule_sha(&fixture.repo, "ah-review/run-GITLINK-PUBLISHED", "sub")
                .expect("read coordinator gitlink")
                .expect("coordinator branch must record a gitlink");
        assert_eq!(
            merged_gitlink, published_sha,
            "the coordinator branch must carry the published submodule commit; {hint}"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn coordinator_merge_accepts_reviewer_branch_without_submodule_gitlink_change() {
        let log_path = write_test_log(
            "coordinator-merge-no-submodule-gitlink-change",
            "over-refusal control: a reviewer branch that touches no gitlink merges even while \
             the submodule clone holds an unpublished commit\n",
        );
        let fixture = init_superproject_with_submodule();
        // An unpublished submodule commit exists, but no branch points at it.
        let unreferenced = commit_in_submodule(&fixture.submodule, "stray.txt", "unreferenced\n");
        create_reviewer_branch(
            &fixture.repo,
            &fixture.base,
            "ah-review-corner-cases-4",
            "superproject-fix.txt",
            "fix that stays in the superproject\n",
        );
        run_git_sync(&fixture.repo, &["switch", "-q", "main"]);

        let targets = vec![ReviewMergeBranch {
            reviewer: "corner-cases".to_string(),
            task_branch: "ah-review-corner-cases-4".to_string(),
        }];
        let outcome = merge_review_branches(
            &fixture.repo,
            "ah-review/run-GITLINK-UNTOUCHED",
            &fixture.base,
            &targets,
            CoordinatorBranchMode::AutoLanding,
            None,
        )
        .await
        .expect("a reviewer branch without a gitlink change must merge");
        let hint = log_failure_hint(&log_path);

        assert!(
            matches!(outcome, ReviewMergeOutcome::Success { .. }),
            "expected a successful coordinator merge, got {outcome:?}; {hint}"
        );
        let merged_gitlink =
            read_submodule_sha(&fixture.repo, "ah-review/run-GITLINK-UNTOUCHED", "sub")
                .expect("read coordinator gitlink")
                .expect("coordinator branch must record a gitlink");
        assert_ne!(
            merged_gitlink, unreferenced,
            "the untouched gitlink must stay at its base value; {hint}"
        );
        assert_eq!(
            merged_gitlink,
            read_submodule_sha(&fixture.repo, &fixture.base, "sub")
                .expect("read base gitlink")
                .expect("base must record a gitlink"),
            "the untouched gitlink must stay at its base value; {hint}"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn push_policy_refuses_unpublished_submodule_gitlink() {
        let log_path = write_test_log(
            "push-policy-unpublished-submodule-gitlink",
            "verifies --push-policy on-pass refuses to publish a branch whose commits bump a \
             gitlink to a local-only submodule commit\n",
        );
        let fixture = init_superproject_with_submodule();
        let local_only_sha =
            commit_in_submodule(&fixture.submodule, "local.txt", "local-only fix\n");
        let review_start_head = read_workspace_head(&fixture.repo);

        // The bad gitlink is already committed on the invoking branch (e.g. it
        // arrived through a manual merge), so only the push guard can stop it.
        record_gitlink(&fixture.repo, &local_only_sha);
        run_git_sync(
            &fixture.repo,
            &["commit", "-qm", "review(idioms): bump sub gitlink"],
        );
        let local_head = rev_parse_sync(&fixture.repo, "main");
        let original_head = capture_original_head(&fixture.repo);

        let error = apply_review_completion_policy(
            &fixture.repo,
            &Ok(ReviewMergeOutcome::NothingToMerge),
            original_head.as_ref(),
            review_start_head.as_deref(),
            ReviewMergePolicy::OnPass,
            ReviewPushPolicy::OnPass,
        )
        .await
        .expect_err("push policy must refuse an unpublished gitlink");
        let message = format!("{error:#}");
        let hint = log_failure_hint(&log_path);

        assert!(
            message.contains("refusing to push"),
            "refusal must be explicit; got: {message}; {hint}"
        );
        assert!(
            message.contains(&format!("commit {local_head}")),
            "refusal must name the commit carrying the bump; got: {message}; {hint}"
        );
        assert!(
            message.contains(&format!("submodule sub -> {local_only_sha}")),
            "refusal must name the submodule and the sha; got: {message}; {hint}"
        );
        assert!(
            message.contains("not reachable from any remote-tracking ref"),
            "refusal must state why the commit is unpublished; got: {message}; {hint}"
        );

        let remote_head = rev_parse_sync(&fixture.superproject_remote, "refs/heads/main");
        assert_eq!(
            remote_head, fixture.base,
            "nothing may reach the remote when the gitlink is unpublished; {hint}"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn push_policy_pushes_published_submodule_gitlink() {
        let log_path = write_test_log(
            "push-policy-published-submodule-gitlink",
            "over-refusal control for the push path: a gitlink bump whose submodule commit is on \
             a remote-tracking ref is pushed normally\n",
        );
        let fixture = init_superproject_with_submodule();
        let published_sha = commit_in_submodule(&fixture.submodule, "shared.txt", "shared fix\n");
        run_git_sync(
            &fixture.submodule,
            &["push", "-q", "origin", "HEAD:refs/heads/main"],
        );
        run_git_sync(&fixture.submodule, &["fetch", "-q", "origin"]);
        let review_start_head = read_workspace_head(&fixture.repo);

        record_gitlink(&fixture.repo, &published_sha);
        run_git_sync(
            &fixture.repo,
            &["commit", "-qm", "review(idioms): bump sub gitlink"],
        );
        let local_head = rev_parse_sync(&fixture.repo, "main");
        let original_head = capture_original_head(&fixture.repo);

        apply_review_completion_policy(
            &fixture.repo,
            &Ok(ReviewMergeOutcome::NothingToMerge),
            original_head.as_ref(),
            review_start_head.as_deref(),
            ReviewMergePolicy::OnPass,
            ReviewPushPolicy::OnPass,
        )
        .await
        .expect("a published gitlink bump must push");

        let hint = log_failure_hint(&log_path);
        let remote_head = rev_parse_sync(&fixture.superproject_remote, "refs/heads/main");
        assert_eq!(
            remote_head, local_head,
            "the published gitlink bump should reach the remote; {hint}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn gitlink_raw_parser_reports_only_new_submodule_gitlink_targets() {
        let log_path = write_test_log(
            "gitlink-raw-parser-new-targets-only",
            "unit-covers the `--raw -z` parser: new and added gitlinks are reported, unchanged \
             pointers, deletions, and regular files are not\n",
        );
        let bumped = "1111111111111111111111111111111111111111";
        let added = "2222222222222222222222222222222222222222";
        let zero = "0".repeat(40);
        let raw = format!(
            ":160000 160000 {old} {bumped} M\0platform\0\
             :000000 160000 {zero} {added} A\0vendor/with space\0\
             :160000 160000 {added} {added} M\0agent-harbor-public\0\
             :160000 000000 {old} {zero} D\0removed-sub\0\
             :100644 100644 {old} {bumped} M\0src/lib.rs\0",
            old = "3333333333333333333333333333333333333333",
        );

        let bumps = parse_raw_gitlink_bumps(raw.as_bytes(), "diff --raw")
            .expect("parser must accept well-formed raw records");
        let hint = log_failure_hint(&log_path);
        assert_eq!(
            bumps,
            vec![
                GitlinkBump {
                    submodule_path: "platform".to_string(),
                    target_sha: bumped.to_string(),
                },
                GitlinkBump {
                    submodule_path: "vendor/with space".to_string(),
                    target_sha: added.to_string(),
                },
            ],
            "only newly recorded gitlink targets need a publication check; {hint}"
        );

        parse_raw_gitlink_bumps(b"platform\0", "diff --raw")
            .expect_err("a record that is not metadata must be rejected rather than ignored");
    }
}
