// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The conformance cases: what `ah review` must keep doing, as data, and the
//! one checker that holds a run to them.
//!
//! A case is a [`RunSpec`] plus an [`Expect`]. The checker is shared, so two
//! cases that differ in one dimension are checked by the same code with one
//! parameter changed (`Designing-Automated-Tests.md`, Core Principle 3), and
//! "does the suite cover X" is a question about this table that a test can ask
//! (see `test_the_suite_covers_an_isolated_working_copy`).
//!
//! Every assertion is phrased in terms an implementation-neutral observer can
//! check: the command's exit status, `ah session report`, the reports under
//! `--output-dir/reports/`, the caller's git repository, and what each
//! reviewer agent recorded about where and when it ran.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use review_harness::behavior::{
    COMMIT_FIX, COMMIT_FIX_DETACHED, CONFLICTING_FIX, NO_FIX, REVIEWER_FAILURE,
};

use crate::run::{RunOutcome, RunSpec, Subject, WorkingCopy, caller_state, git, git_succeeds};

/// How the reviewers' executions must relate in time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Concurrency {
    /// All of them at once: every reviewer passed the rendezvous and every
    /// recorded interval overlaps every other.
    AllAtOnce,
    /// One at a time: each reviewer finished before the next one started.
    OneAtATime,
}

/// Where the reviewers' fixes must end up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Merge {
    /// In-place review: the reviewer committed into the caller's own branch,
    /// and no coordinator branch is created.
    IntoTheCheckout,
    /// The coordinator branch `ah-review/<run-id>` holds exactly these
    /// reviewers' fixes, and the caller's checkout is left where it was for
    /// the caller to merge (`--merge-policy manual`, the default).
    CoordinatorBranch { contains: &'static [&'static str] },
    /// The coordinator merge stops on a conflict between reviewers
    /// (`--loop rigid`): the run fails, says so, and every reviewer's commit
    /// is preserved in the caller's repository for a hand resolution.
    StopsOnConflict,
}

/// What must be left behind once the run is over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cleanup {
    /// Nothing was allocated: an in-place run.
    NothingAllocated,
    /// Every reviewer workspace is gone, and no per-reviewer branch remains in
    /// the caller's repository — only the coordinator branch.
    Released,
    /// The reviewer workspaces outlive the run because its outcome needs a
    /// human, and `ah review cleanup <run-dir>` then releases them.
    KeptUntilCleanupCommand,
}

/// Everything a case requires of a run.
#[derive(Clone, Debug)]
pub struct Expect {
    /// The command's exit status is success.
    pub succeeds: bool,
    pub concurrency: Option<Concurrency>,
    /// Reviewers whose committed fix must be reachable from a branch of the
    /// caller's repository after the run: the work reached the caller.
    pub fixes_reach_caller: &'static [&'static str],
    pub merge: Merge,
    pub cleanup: Cleanup,
    /// `ah session report <run-id>`'s verdict line contains
    /// `review <run-id> <outcome>`, followed by `: <tally>` when a tally is
    /// expected.
    pub report_outcome: &'static str,
    /// `None` where the shipped command states no per-reviewer tally: the
    /// in-place path finishes its report without one (measured:
    /// `review <id> succeeded after 17s`). The outcome is still pinned there;
    /// a tally is not invented for a shape that has never printed one.
    pub report_tally: Option<&'static str>,
    /// And, when set, also names this (e.g. the failing phase).
    pub report_mentions: Option<&'static str>,
}

/// One conformance case.
#[derive(Clone, Debug)]
pub struct Case {
    pub spec: RunSpec,
    pub expect: Expect,
}

impl Case {
    /// Whether this case runs reviewers outside the caller's checkout AND
    /// requires a reviewer's commit to reach the caller — the shape that would
    /// have caught the branch loss.
    pub fn asserts_isolated_work_reaches_caller(&self) -> bool {
        self.spec.working_copy.is_isolated() && !self.expect.fixes_reach_caller.is_empty()
    }

    /// Whether this case fails when the run does not collect reviewer
    /// branches: some reviewer whose fix must reach the caller leaves that fix
    /// where the caller's refs do not already reach it. That is a reviewer in
    /// a workspace with its own object store (cow-overlay), or a reviewer that
    /// committed on a detached HEAD in any isolated workspace, whose task
    /// branch still names the base commit.
    ///
    /// A plain `worktree` case is NOT collection-sensitive: the worktree
    /// shares the caller's refs, so an attached commit is on the caller's
    /// task branch the moment it is made.
    pub fn depends_on_collection(&self) -> bool {
        self.spec.working_copy.is_isolated()
            && self.expect.fixes_reach_caller.iter().any(|reviewer| {
                self.spec.working_copy == WorkingCopy::CowOverlay
                    || self.spec.reviewers.iter().any(|(name, behavior)| {
                        name == reviewer && *behavior == COMMIT_FIX_DETACHED
                    })
            })
    }
}

/// The suite. Order is documentation only; cases are independent.
pub fn catalogue() -> Vec<Case> {
    vec![
        // `ah review`'s default execution shape, through `changes`.
        Case {
            spec: RunSpec {
                label: "in-place-single-reviewer",
                subject: Subject::LastCommit,
                working_copy: WorkingCopy::InPlace,
                reviewers: &[("security", COMMIT_FIX)],
                jobs: None,
                rendezvous: false,
                loop_mode: None,
            },
            expect: Expect {
                succeeds: true,
                concurrency: None,
                fixes_reach_caller: &["security"],
                merge: Merge::IntoTheCheckout,
                cleanup: Cleanup::NothingAllocated,
                report_outcome: "succeeded",
                report_tally: None,
                report_mentions: None,
            },
        },
        // Fan-out with concurrency: both reviewers at once in their own
        // worktrees, both fixes merged onto the coordinator branch.
        Case {
            spec: RunSpec {
                label: "worktree-concurrent-fan-out",
                subject: Subject::Codebase,
                working_copy: WorkingCopy::Worktree,
                reviewers: &[("security", COMMIT_FIX), ("architecture", COMMIT_FIX)],
                jobs: Some(2),
                rendezvous: true,
                loop_mode: None,
            },
            expect: Expect {
                succeeds: true,
                concurrency: Some(Concurrency::AllAtOnce),
                fixes_reach_caller: &["security", "architecture"],
                merge: Merge::CoordinatorBranch {
                    contains: &["security", "architecture"],
                },
                cleanup: Cleanup::Released,
                report_outcome: "succeeded",
                report_tally: Some("2 reviewers, 2 passed, 0 failed"),
                report_mentions: None,
            },
        },
        // `--jobs 1` serialises the same fan-out, and a reviewer that found
        // nothing to fix merges as a no-op rather than being dropped.
        Case {
            spec: RunSpec {
                label: "worktree-one-at-a-time-with-a-clean-reviewer",
                subject: Subject::Codebase,
                working_copy: WorkingCopy::Worktree,
                reviewers: &[("security", COMMIT_FIX), ("architecture", NO_FIX)],
                jobs: Some(1),
                rendezvous: false,
                loop_mode: None,
            },
            expect: Expect {
                succeeds: true,
                concurrency: Some(Concurrency::OneAtATime),
                fixes_reach_caller: &["security"],
                merge: Merge::CoordinatorBranch {
                    contains: &["security"],
                },
                cleanup: Cleanup::Released,
                report_outcome: "succeeded",
                report_tally: Some("2 reviewers, 2 passed, 0 failed"),
                report_mentions: None,
            },
        },
        // The coordinator merge's conflict path.
        Case {
            spec: RunSpec {
                label: "worktree-reviewers-conflict",
                subject: Subject::Codebase,
                working_copy: WorkingCopy::Worktree,
                reviewers: &[
                    ("security", CONFLICTING_FIX),
                    ("architecture", CONFLICTING_FIX),
                ],
                jobs: Some(2),
                rendezvous: false,
                loop_mode: Some("rigid"),
            },
            expect: Expect {
                succeeds: false,
                concurrency: None,
                fixes_reach_caller: &["security", "architecture"],
                merge: Merge::StopsOnConflict,
                cleanup: Cleanup::KeptUntilCleanupCommand,
                // Every reviewer passed; the run's own merge did not. The
                // verdict must say the second, not only the first.
                report_outcome: "failed",
                report_tally: Some("2 reviewers, 2 passed, 0 failed"),
                report_mentions: Some("merge"),
            },
        },
        // A failing reviewer fails the run without costing its sibling's fix.
        Case {
            spec: RunSpec {
                label: "worktree-one-reviewer-fails",
                subject: Subject::Codebase,
                working_copy: WorkingCopy::Worktree,
                reviewers: &[("security", COMMIT_FIX), ("architecture", REVIEWER_FAILURE)],
                jobs: Some(2),
                rendezvous: false,
                loop_mode: None,
            },
            expect: Expect {
                succeeds: false,
                concurrency: None,
                fixes_reach_caller: &["security"],
                merge: Merge::CoordinatorBranch {
                    contains: &["security"],
                },
                cleanup: Cleanup::Released,
                report_outcome: "failed",
                report_tally: Some("2 reviewers, 1 passed, 1 failed"),
                report_mentions: None,
            },
        },
        // Collection, on every host: a reviewer that committed on a detached
        // HEAD leaves its task branch at the base commit, so even a worktree
        // — which shares the caller's refs — loses the fix unless the run
        // collects the reviewer's HEAD. Unlike the cow-overlay case below it
        // needs no copy-on-write filesystem, so a missing collection step
        // fails this case wherever the suite runs.
        Case {
            spec: RunSpec {
                label: "worktree-reviewer-commits-on-a-detached-head",
                subject: Subject::Codebase,
                working_copy: WorkingCopy::Worktree,
                reviewers: &[
                    ("security", COMMIT_FIX_DETACHED),
                    ("architecture", COMMIT_FIX),
                ],
                jobs: Some(2),
                rendezvous: false,
                loop_mode: None,
            },
            expect: Expect {
                succeeds: true,
                concurrency: None,
                fixes_reach_caller: &["security", "architecture"],
                merge: Merge::CoordinatorBranch {
                    contains: &["security", "architecture"],
                },
                cleanup: Cleanup::Released,
                report_outcome: "succeeded",
                report_tally: Some("2 reviewers, 2 passed, 0 failed"),
                report_mentions: None,
            },
        },
        // The blind spot that hid the branch loss: workspaces with their own
        // object store. Without collection, neither fix reaches the caller.
        Case {
            spec: RunSpec {
                label: "cow-overlay-separate-object-store",
                subject: Subject::Codebase,
                working_copy: WorkingCopy::CowOverlay,
                reviewers: &[("security", COMMIT_FIX), ("architecture", COMMIT_FIX)],
                jobs: Some(2),
                rendezvous: false,
                loop_mode: None,
            },
            expect: Expect {
                succeeds: true,
                concurrency: None,
                fixes_reach_caller: &["security", "architecture"],
                merge: Merge::CoordinatorBranch {
                    contains: &["security", "architecture"],
                },
                cleanup: Cleanup::Released,
                report_outcome: "succeeded",
                report_tally: Some("2 reviewers, 2 passed, 0 failed"),
                report_mentions: None,
            },
        },
    ]
}

/// The file a `commit-fix` reviewer creates, and what it contains. Mirrors the
/// scripted agent's `run_named_fix`.
fn fix_file(reviewer: &str) -> (String, String) {
    (
        format!("src/review_fix_{}.rs", reviewer.replace('-', "_")),
        format!("// Conformance fix committed by the {reviewer} reviewer.\n"),
    )
}

/// Whether a reviewer playing `behavior` writes a report at all.
fn reports(behavior: &str) -> bool {
    matches!(
        behavior,
        COMMIT_FIX | COMMIT_FIX_DETACHED | CONFLICTING_FIX | NO_FIX
    )
}

/// One aspect of a run's conformance, checked against its case.
type AspectCheck = fn(&Case, &RunOutcome) -> Result<()>;

/// Hold one run to its case. Every check runs; the failures are returned
/// together, so one red run says everything that is wrong with it.
pub fn check(case: &Case, run: &RunOutcome) -> Vec<String> {
    let checks: [(&str, AspectCheck); 8] = [
        ("terminal state", check_terminal_state),
        ("fan-out", check_fan_out),
        ("workspace preparation", check_workspace_preparation),
        ("concurrency", check_concurrency),
        ("branch collection", check_collection),
        ("coordinator merge", check_merge),
        ("report archiving", check_archive),
        ("cleanup", check_cleanup),
    ];
    checks
        .iter()
        .filter_map(|(aspect, check)| {
            check(case, run)
                .err()
                .map(|error| format!("{aspect}: {error:#}\n  {}", run.hint()))
        })
        .collect()
}

/// Exit status, and `ah session report`'s account of how the run ended.
fn check_terminal_state(case: &Case, run: &RunOutcome) -> Result<()> {
    ensure!(
        run.status.success() == case.expect.succeeds,
        "ah review exited {} but the case expects {}",
        run.status,
        if case.expect.succeeds {
            "success"
        } else {
            "failure"
        }
    );
    let report = run.ah(&["session", "report", &run.run_id])?;
    ensure!(
        report.status.success(),
        "`ah session report {}` failed: {}",
        run.run_id,
        String::from_utf8_lossy(&report.stderr).trim()
    );
    let text = String::from_utf8_lossy(&report.stdout);
    let verdict = text.lines().next().unwrap_or_default();
    let expected = match case.expect.report_tally {
        Some(tally) => format!(
            "review {} {}: {tally}",
            run.run_id, case.expect.report_outcome
        ),
        None => format!("review {} {}", run.run_id, case.expect.report_outcome),
    };
    ensure!(
        verdict.contains(&expected),
        "the session report's verdict is {verdict:?}; expected it to contain {expected:?}"
    );
    if let Some(mention) = case.expect.report_mentions {
        ensure!(
            verdict.contains(mention),
            "the session report's verdict {verdict:?} does not name {mention:?}"
        );
    }
    Ok(())
}

/// Every reviewer the case named ran, and no other.
fn check_fan_out(case: &Case, run: &RunOutcome) -> Result<()> {
    let expected: BTreeSet<&str> = case.spec.reviewer_names().into_iter().collect();
    let ran: BTreeSet<&str> = run.traces.iter().map(|trace| trace.reviewer.as_str()).collect();
    ensure!(
        ran == expected,
        "reviewers that ran: {ran:?}; reviewers requested: {expected:?}"
    );
    for (reviewer, behavior) in case.spec.reviewers {
        let traces = run.traces_of(reviewer);
        for trace in &traces {
            // The fixture, not the command, would be at fault here — but a
            // reviewer that did not play its script makes every other
            // assertion about it meaningless, so it is checked first.
            ensure!(
                trace.behavior == *behavior,
                "{reviewer} played {:?} instead of its scripted {behavior:?}",
                trace.behavior
            );
            if reports(behavior) {
                ensure!(
                    trace.error.is_none(),
                    "{reviewer}'s scripted {behavior} failed inside its workspace {}: {:?}",
                    trace.cwd.display(),
                    trace.error
                );
            }
        }
        if *behavior == COMMIT_FIX_DETACHED {
            // The premise of the case, checked rather than assumed: the
            // reviewer started on a branch and finished off it, so that
            // branch does not hold its fix by itself.
            for trace in &traces {
                ensure!(
                    trace.head_ref_at_start.is_some(),
                    "{reviewer} started on a detached HEAD, so its workspace had no task branch \
                     for the scripted detach to leave behind"
                );
                ensure!(
                    trace.head_ref_at_finish.is_none(),
                    "{reviewer} was scripted to finish on a detached HEAD but finished on {:?}",
                    trace.head_ref_at_finish
                );
            }
        }
        if reports(behavior) {
            // A reviewer whose report passed every gate is launched exactly
            // once; a second launch would be a nudge nobody asked for.
            ensure!(
                traces.len() == 1,
                "{reviewer} was launched {} times; a reviewer that reports cleanly runs once",
                traces.len()
            );
        }
    }
    Ok(())
}

/// Where each reviewer was run, per `--working-copy`.
fn check_workspace_preparation(case: &Case, run: &RunOutcome) -> Result<()> {
    let repo = canonical(&run.repo());
    let caller_store = canonical(&PathBuf::from(git(
        &run.repo(),
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?));
    let mut workspaces = BTreeSet::new();
    for trace in &run.traces {
        let store = trace
            .git_common_dir
            .as_deref()
            .map(canonical)
            .with_context(|| format!("{} did not run in a git checkout", trace.reviewer))?;
        ensure!(
            trace.head_at_start.as_deref() == Some(run.caller_before.head.as_str()),
            "{} started at {:?}, not at the caller's HEAD {}",
            trace.reviewer,
            trace.head_at_start,
            run.caller_before.head
        );
        match case.spec.working_copy {
            WorkingCopy::InPlace => {
                ensure!(
                    trace.cwd == repo,
                    "an in-place reviewer must run in the caller's checkout {}, not {}",
                    repo.display(),
                    trace.cwd.display()
                );
            }
            WorkingCopy::Worktree | WorkingCopy::CowOverlay => {
                ensure!(
                    trace.cwd != repo && !trace.cwd.starts_with(&repo),
                    "an isolated reviewer must not run in the caller's checkout, but {} ran in {}",
                    trace.reviewer,
                    trace.cwd.display()
                );
                if trace_reports(case, &trace.reviewer) {
                    ensure!(
                        workspaces.insert(trace.cwd.clone()),
                        "{} shares its workspace {} with a sibling reviewer",
                        trace.reviewer,
                        trace.cwd.display()
                    );
                }
            }
        }
        match case.spec.working_copy {
            WorkingCopy::InPlace | WorkingCopy::Worktree => ensure!(
                store == caller_store,
                "{} committed to {}, not the caller's object store {}",
                trace.reviewer,
                store.display(),
                caller_store.display()
            ),
            // The property that makes this arm worth having: the reviewer's
            // commits do NOT land in the caller's object store by themselves.
            WorkingCopy::CowOverlay => ensure!(
                store != caller_store,
                "a cow-overlay reviewer must have its own object store, but {} committed \
                 straight into the caller's {} — this arm would not exercise collection",
                trace.reviewer,
                caller_store.display()
            ),
        }
    }
    Ok(())
}

fn trace_reports(case: &Case, reviewer: &str) -> bool {
    case.spec
        .reviewers
        .iter()
        .any(|(name, behavior)| *name == reviewer && reports(behavior))
}

/// `--jobs`, observed through when each reviewer actually ran.
fn check_concurrency(case: &Case, run: &RunOutcome) -> Result<()> {
    let Some(concurrency) = case.expect.concurrency else {
        return Ok(());
    };
    let traces = &run.traces;
    ensure!(
        traces.len() >= 2,
        "concurrency needs at least two reviewer runs"
    );
    match concurrency {
        Concurrency::AllAtOnce => {
            for trace in traces {
                ensure!(
                    trace.rendezvous_met == Some(true),
                    "{} waited at the rendezvous and its siblings never arrived",
                    trace.reviewer
                );
            }
            let latest_start = traces.iter().map(|trace| trace.started_unix_ms).max();
            let earliest_finish = traces.iter().map(|trace| trace.finished_unix_ms).min();
            ensure!(
                latest_start < earliest_finish,
                "the reviewers' executions do not overlap: last start {latest_start:?}, first \
                 finish {earliest_finish:?}"
            );
        }
        Concurrency::OneAtATime => {
            for pair in traces.windows(2) {
                ensure!(
                    pair[0].finished_unix_ms <= pair[1].started_unix_ms,
                    "{} started at {} before {} finished at {}, with --jobs {:?}",
                    pair[1].reviewer,
                    pair[1].started_unix_ms,
                    pair[0].reviewer,
                    pair[0].finished_unix_ms,
                    case.spec.jobs
                );
            }
        }
    }
    Ok(())
}

/// Each named reviewer's commit is reachable from a branch of the caller's
/// repository — so it survives the destruction of the workspace it was made
/// in.
fn check_collection(case: &Case, run: &RunOutcome) -> Result<()> {
    let repo = run.repo();
    for reviewer in case.expect.fixes_reach_caller {
        let commit = reviewer_commit(run, reviewer)?;
        ensure!(
            git_succeeds(&repo, &["cat-file", "-e", &format!("{commit}^{{commit}}")]),
            "{reviewer}'s commit {commit} is not in the caller's repository at all"
        );
        let holders = git(
            &repo,
            &[
                "for-each-ref",
                "--contains",
                &commit,
                "--format=%(refname)",
                "refs/heads",
            ],
        )?;
        ensure!(
            !holders.is_empty(),
            "{reviewer}'s commit {commit} is in the caller's object store but no branch \
             reaches it, so the next gc may drop it"
        );
    }
    Ok(())
}

/// The commit a reviewer made: where its HEAD was when it finished, if that
/// moved from where it started.
fn reviewer_commit(run: &RunOutcome, reviewer: &str) -> Result<String> {
    let traces = run.traces_of(reviewer);
    let trace = traces.last().with_context(|| format!("{reviewer} never ran"))?;
    let commit = trace
        .head_at_finish
        .clone()
        .with_context(|| format!("{reviewer} recorded no HEAD"))?;
    ensure!(
        trace.head_at_start.as_deref() != Some(commit.as_str()),
        "{reviewer} was scripted to commit but its HEAD never moved"
    );
    Ok(commit)
}

/// Where the fixes ended up, and that the caller's checkout was respected.
fn check_merge(case: &Case, run: &RunOutcome) -> Result<()> {
    let repo = run.repo();
    let coordinator = format!("ah-review/{}", run.run_id);
    let coordinator_ref = format!("refs/heads/{coordinator}");
    let has_coordinator = git_succeeds(
        &repo,
        &["show-ref", "--verify", "--quiet", &coordinator_ref],
    );
    let caller_after = caller_state(&repo)?;
    match case.expect.merge {
        Merge::IntoTheCheckout => {
            ensure!(
                !has_coordinator,
                "an in-place review must not create {coordinator}"
            );
            for reviewer in case.expect.fixes_reach_caller {
                let commit = reviewer_commit(run, reviewer)?;
                ensure!(
                    git_succeeds(&repo, &["merge-base", "--is-ancestor", &commit, "HEAD"]),
                    "{reviewer}'s in-place commit {commit} is not on the caller's branch"
                );
            }
            ensure!(
                caller_after.branch == run.caller_before.branch,
                "the caller was moved from {} to {}",
                run.caller_before.branch,
                caller_after.branch
            );
        }
        Merge::CoordinatorBranch { contains } => {
            ensure!(has_coordinator, "{coordinator} was not created");
            ensure!(
                caller_after == run.caller_before,
                "the caller's checkout moved from {:?} to {:?}; with --merge-policy manual the \
                 coordinator branch is handed off, not landed",
                run.caller_before,
                caller_after
            );
            for reviewer in contains {
                let commit = reviewer_commit(run, reviewer)?;
                ensure!(
                    git_succeeds(
                        &repo,
                        &["merge-base", "--is-ancestor", &commit, &coordinator]
                    ),
                    "{reviewer}'s commit {commit} was not merged into {coordinator}"
                );
                let (path, content) = fix_file(reviewer);
                let merged = git(&repo, &["show", &format!("{coordinator}:{path}")])?;
                ensure!(
                    format!("{merged}\n") == content,
                    "{coordinator}:{path} holds {merged:?}, not {reviewer}'s fix"
                );
                ensure!(
                    !repo.join(&path).exists(),
                    "{reviewer}'s fix {path} appeared in the caller's working tree"
                );
            }
            // Nothing beyond the reviewers' own fixes reached the branch.
            let changed = git(
                &repo,
                &["diff", "--name-only", &run.caller_before.head, &coordinator],
            )?;
            let expected: BTreeSet<String> =
                contains.iter().map(|reviewer| fix_file(reviewer).0).collect();
            let actual: BTreeSet<String> = changed.lines().map(str::to_string).collect();
            ensure!(
                actual == expected,
                "{coordinator} changes {actual:?} relative to the caller; expected exactly \
                 {expected:?}"
            );
        }
        Merge::StopsOnConflict => {
            ensure!(
                !run.status.success(),
                "a coordinator merge conflict must fail the run"
            );
            let said = format!("{}\n{}", run.stdout, run.stderr).to_lowercase();
            ensure!(
                said.contains("conflict"),
                "the run failed on a merge conflict without saying so"
            );
            ensure!(
                caller_after == run.caller_before,
                "the caller's checkout moved from {:?} to {:?} while a conflict was left for \
                 them to resolve",
                run.caller_before,
                caller_after
            );
        }
    }
    Ok(())
}

/// Each reviewer that reported has its report archived under
/// `--output-dir`, where it outlives the workspace it was written in.
fn check_archive(case: &Case, run: &RunOutcome) -> Result<()> {
    for (reviewer, behavior) in case.spec.reviewers {
        let name = format!("ah-review-{reviewer}.json");
        // An isolated reviewer writes inside its own workspace, so the run
        // must copy the report out to `reports/` before that workspace goes.
        // An in-place reviewer writes into the run directory directly.
        let archived = if case.spec.working_copy.is_isolated() {
            run.run_dir.join("reports").join(&name)
        } else {
            run.run_dir.join(&name)
        };
        if !reports(behavior) {
            ensure!(
                !archived.exists(),
                "{reviewer} wrote no report, yet {} exists",
                archived.display()
            );
            continue;
        }
        let report: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&archived).with_context(|| {
                format!(
                    "{reviewer}'s report was not archived at {}",
                    archived.display()
                )
            })?)
            .with_context(|| format!("{} is not JSON", archived.display()))?;
        ensure!(
            report.get("verdict").and_then(|verdict| verdict.as_str()) == Some("pass"),
            "{}'s verdict is {:?}",
            archived.display(),
            report.get("verdict")
        );
        if matches!(*behavior, COMMIT_FIX | COMMIT_FIX_DETACHED) {
            let (path, _) = fix_file(reviewer);
            let claimed = report
                .get("fixes_applied")
                .and_then(|fixes| fixes.as_array())
                .is_some_and(|fixes| {
                    fixes.iter().any(|fix| fix.get("path").and_then(|p| p.as_str()) == Some(&path))
                });
            ensure!(
                claimed,
                "{} does not carry {reviewer}'s fix {path}",
                archived.display()
            );
        }
    }
    Ok(())
}

/// What the run left allocated.
fn check_cleanup(case: &Case, run: &RunOutcome) -> Result<()> {
    let repo = run.repo();
    let workspaces: BTreeSet<PathBuf> = run.traces.iter().map(|trace| trace.cwd.clone()).collect();
    match case.expect.cleanup {
        Cleanup::NothingAllocated => {
            ensure!(
                workspaces.iter().all(|workspace| *workspace == canonical(&repo)),
                "an in-place run ran reviewers outside the caller's checkout: {workspaces:?}"
            );
        }
        Cleanup::Released => {
            ensure_released(&repo, &workspaces)?;
            let leftovers = git(
                &repo,
                &[
                    "for-each-ref",
                    "--format=%(refname:short)",
                    "refs/heads/ah-review-*",
                ],
            )?;
            ensure!(
                leftovers.is_empty(),
                "per-reviewer branches survived the run: {leftovers}"
            );
        }
        Cleanup::KeptUntilCleanupCommand => {
            for workspace in &workspaces {
                ensure!(
                    workspace.exists(),
                    "{} was released while the run's outcome still needs it",
                    workspace.display()
                );
            }
            let run_dir = run.run_dir.to_string_lossy().into_owned();
            let cleanup = run.ah(&["review", "cleanup", &run_dir])?;
            ensure!(
                cleanup.status.success(),
                "`ah review cleanup {run_dir}` failed: {}",
                String::from_utf8_lossy(&cleanup.stderr).trim()
            );
            ensure_released(&repo, &workspaces)?;
        }
    }
    Ok(())
}

/// No workspace directory remains, and the caller's repository no longer
/// lists any of them as a worktree.
fn ensure_released(repo: &Path, workspaces: &BTreeSet<PathBuf>) -> Result<()> {
    let listed = git(repo, &["worktree", "list", "--porcelain"])?;
    for workspace in workspaces {
        ensure!(
            !workspace.exists(),
            "reviewer workspace {} survived the run",
            workspace.display()
        );
        ensure!(
            !listed.contains(&*workspace.to_string_lossy()),
            "the caller still lists {} as a worktree",
            workspace.display()
        );
    }
    Ok(())
}

fn canonical(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}
