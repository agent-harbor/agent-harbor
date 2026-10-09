// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `ah review` conformance suite.
//!
//! M1 of `milestones/2026-09-28-ah-review-as-an-ah-lib-workflow.milestones.org`
//! pinned, before `ah review`'s loop body moved out of Rust into an ah-lib loop,
//! what the command does that must keep working — with tests that run against
//! *either* implementation, so the migration is provably behaviour-preserving
//! rather than hopefully so. M1 ran it against the Rust loop body (7 of 7, the
//! baseline the milestone file records); M2 moved the loop to
//! `ah-lib/loops/review-fan-out.ts`, deleted the Rust one, and runs the same
//! catalogue, unchanged, against the command that now exists.
//!
//! ## Why there is no Rust-implementation test any more
//!
//! `test_the_conformance_suite_passes_against_the_rust_implementation` was the
//! baseline, and its subject is gone: M2 deleted the Rust loop body (guarded by
//! `crates/ah-cli/tests/review_is_a_workflow.rs`). Kept, it would have run the
//! same `ah` binary as the ah-lib test under a name that claimed otherwise — a
//! test that passes against nothing it is named for. Its result is history, and
//! is recorded as such in the milestone file; the catalogue it ran is the one
//! below, case for case.
//!
//! ## What is pinned
//!
//! Each case in [`cases::catalogue`] is one real `ah review` run, held by one
//! shared checker to every aspect the milestone names:
//!
//! - **reviewer fan-out and concurrency** — every requested reviewer runs, each
//!   once; `--jobs 2` runs two at once and `--jobs 1` one at a time, observed
//!   through when each reviewer agent actually ran;
//! - **workspace preparation per working-copy mode** — `in-place` reviewers run
//!   in the caller's checkout, `worktree` reviewers in their own worktree over
//!   the caller's object store, `cow-overlay` reviewers in a clone with an
//!   object store of their own, all starting from the caller's HEAD;
//! - **branch collection** — a reviewer's commit is reachable from a branch of
//!   the caller's repository after the run;
//! - **the coordinator merge** — fixes land on `ah-review/<run-id>` without
//!   moving the caller's checkout, and two conflicting fixes stop the merge,
//!   fail the run and say so (`--loop rigid`);
//! - **report archiving** — each reviewer's report is archived under
//!   `--output-dir` (`reports/` for an isolated reviewer), outliving its workspace;
//! - **cleanup** — workspaces and per-reviewer branches are released, or kept
//!   exactly when the outcome needs a human, until `ah review cleanup`;
//! - **the run's terminal state** — the exit status, and the verdict
//!   `ah session report <run-id>` gives, including a run whose reviewers all
//!   passed but whose merge did not.
//!
//! ## How it stays implementation-neutral
//!
//! Cases observe only the CLI surface ([`subject`] lists what that means) and
//! what the scripted reviewer agent recorded about its own execution. The
//! agent is `review-conformance-agent` — review-harness's
//! `fake-claude-reviewer`, built under a second name — selected through the
//! production `AH_CLAUDE_BINARY` override, which sits below whichever loop
//! launches it. M2 added `test_the_conformance_suite_passes_against_the_ah_lib_loop`
//! as a call to [`run_suite`] with a different [`subject::ReviewImplementation`],
//! and changed no case. Before any case runs, the subject proves it is the
//! ah-lib loop ([`subject::ReviewImplementation::assert_is_the_ah_lib_loop`]),
//! so the suite cannot report green about an implementation it never reached.
//!
//! ## Which cases catch a missing collection step
//!
//! An ordinary `worktree` run cannot detect a missing branch-collection step,
//! because worktrees share the caller's refs; that is how the loss shipped.
//! Two cases can, and [`test_the_suite_covers_an_isolated_working_copy`]
//! requires both to exist and runs them:
//!
//! - `worktree-reviewer-commits-on-a-detached-head` runs on every host. One
//!   reviewer commits its fix after detaching HEAD, so its task branch still
//!   names the base commit and only collecting the reviewer's HEAD brings the
//!   fix home. This is the guard that holds wherever the suite runs.
//! - `cow-overlay-separate-object-store` is the shape the data loss actually
//!   happened in: reviewers commit into an object store the caller does not
//!   share. It runs on the ZFS test dataset ([`cow`] says why ZFS and how it
//!   is found). On a host without it the case is recorded as skipped through
//!   `ci-skip-tracker` — visible in `just test-results`, never silent — and
//!   `AH_REVIEW_CONFORMANCE_REQUIRE_COW=1` turns that absence into a failure
//!   for hosts that are meant to have it.

mod cases;
mod cow;
mod run;
mod subject;

use anyhow::Result;

use crate::cases::Case;
use crate::cow::{CowHost, cow_is_required, detect_cow_host};
use crate::run::{WorkingCopy, run_review};
use crate::subject::ReviewImplementation;

/// Run `cases` against `implementation`, concurrently, and fail with every
/// violation of every case.
///
/// Cases are independent — each has its own repository, home, ledger and
/// output directory — so they run in parallel; a scripted run spends most of
/// its time in process start-up, not on the CPU.
fn run_suite(implementation: &ReviewImplementation, cases: &[Case]) -> Result<()> {
    let needs_cow = cases.iter().any(|case| case.spec.working_copy == WorkingCopy::CowOverlay);
    let cow: Option<Result<CowHost, String>> = needs_cow.then(detect_cow_host);
    let cow_host = cow.as_ref().and_then(|detected| detected.as_ref().ok());

    let mut failures: Vec<String> = Vec::new();
    let mut runnable: Vec<&Case> = Vec::new();
    for case in cases {
        if case.spec.working_copy == WorkingCopy::CowOverlay && cow_host.is_none() {
            let reason = match &cow {
                Some(Err(reason)) => reason.clone(),
                _ => "no copy-on-write host was detected".to_string(),
            };
            if cow_is_required() {
                failures.push(format!(
                    "{}: {} is set but this host has no copy-on-write provider: {reason}",
                    case.spec.label,
                    cow::REQUIRE_COW_ENV
                ));
            } else {
                let name = format!(
                    "review_conformance::{}::{}",
                    implementation.name, case.spec.label
                );
                let why = format!("cow-overlay arm needs a copy-on-write host: {reason}");
                ci_skip_tracker::record_skipped_test(&name, &why);
            }
            continue;
        }
        runnable.push(case);
    }

    let results: Vec<(String, Result<Vec<String>>)> = std::thread::scope(|scope| {
        let handles: Vec<_> = runnable
            .iter()
            .map(|case| {
                let case: &Case = case;
                scope.spawn(move || {
                    let outcome = run_review(implementation, &case.spec, cow_host).map(|run| {
                        let mut violations = cases::check(case, &run);
                        if !violations.is_empty() {
                            violations.push(run.keep_fixture());
                        }
                        violations
                    });
                    (case.spec.label.to_string(), outcome)
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| match handle.join() {
                Ok(result) => result,
                Err(_) => (
                    "<unknown>".to_string(),
                    Err(anyhow::anyhow!("a case's thread panicked")),
                ),
            })
            .collect()
    });
    for (label, result) in results {
        match result {
            Ok(violations) => failures
                .extend(violations.into_iter().map(|violation| format!("{label}: {violation}"))),
            Err(error) => failures.push(format!("{label}: could not run: {error:#}")),
        }
    }

    anyhow::ensure!(
        failures.is_empty(),
        "`ah review` ({}) violates the conformance suite in {} place(s):\n\n{}",
        implementation.name,
        failures.len(),
        failures.join("\n\n")
    );
    Ok(())
}

/// The migration's definition of done: the ah-lib loop satisfies every case
/// the Rust loop body satisfied, with no case changed.
///
/// The subject first proves it is the ah-lib loop — `ah review` entering a
/// project loop from the ah-lib overlay, which delegates to the shipped one —
/// so a binary whose review never reaches ah-lib fails here by name.
///
/// @tag review
/// @tag e2e
/// @tag conformance
#[test]
fn test_the_conformance_suite_passes_against_the_ah_lib_loop() -> Result<()> {
    let implementation = ReviewImplementation::ah_lib_loop();
    implementation.assert_is_the_ah_lib_loop()?;
    run_suite(&implementation, &cases::catalogue())
}

/// The suite reviews somewhere other than in place, and there asserts that a
/// reviewer's commit reaches the caller in a way that depends on the run
/// collecting it.
///
/// Two halves. The first is about the suite: its catalogue must contain a
/// `worktree` case AND a `cow-overlay` case that require a reviewer's work to
/// reach the caller, and among them a collection-dependent case that needs no
/// copy-on-write host — so the blind spot that hid the branch loss (a suite
/// that only ever reviews in place, or only in ways a missing collection step
/// cannot affect) cannot come back by a case being edited away, nor survive
/// on every host that lacks ZFS. The second runs the collection-dependent
/// cases, so the claim is about what the command does and not only about what
/// the table says.
///
/// Both of those cases fail when branch collection is removed from the
/// command: without it the detached reviewer's task branch still names the
/// base commit, and the cow-overlay reviewers' commits exist only in clones
/// the caller does not share, so the coordinator merge has nothing of theirs
/// to merge.
///
/// @tag review
/// @tag e2e
/// @tag conformance
#[test]
fn test_the_suite_covers_an_isolated_working_copy() -> Result<()> {
    let catalogue = cases::catalogue();
    let isolated: Vec<Case> = catalogue
        .into_iter()
        .filter(Case::asserts_isolated_work_reaches_caller)
        .collect();
    for mode in [WorkingCopy::Worktree, WorkingCopy::CowOverlay] {
        anyhow::ensure!(
            isolated.iter().any(|case| case.spec.working_copy == mode),
            "the conformance suite has no {} case that asserts a reviewer's commit reaches \
             the caller",
            mode.flag()
        );
    }
    let collection_dependent: Vec<Case> =
        isolated.into_iter().filter(Case::depends_on_collection).collect();
    anyhow::ensure!(
        collection_dependent
            .iter()
            .any(|case| case.spec.working_copy != WorkingCopy::CowOverlay),
        "every conformance case that fails without branch collection needs a copy-on-write \
         host, so on a host without one (CI among them) nothing guards collection"
    );

    // The rest of the isolated cases run in the suite test above.
    let implementation = ReviewImplementation::ah_lib_loop();
    implementation.assert_is_the_ah_lib_loop()?;
    run_suite(&implementation, &collection_dependent)
}
