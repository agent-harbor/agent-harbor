// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![allow(clippy::disallowed_methods)] // the review commands narrate themselves on stdout

//! A review run's account of itself: its phases, the disposition of its
//! resources and the retries its schema gate spent — the vocabulary the run's
//! session report, `session.finished` and `ah session show` all read.
//!
//! The loop resolves the phases (`ah-lib/loops/review-fan-out.ts`,
//! `PhaseLedger`); the dispatcher writes them where a caller reads them
//! (`super::run`).

use ah_notification_routing::RunStep;

/// The step that brings each reviewer's commits into the caller's repository.
pub const REVIEW_STEP_COLLECTION: &str = "collection";

/// The coordinator merge onto `ah-review/<run-id>`.
pub const REVIEW_STEP_MERGE: &str = "merge";

/// `--merge-policy`/`--push-policy` work that happens after the merge.
pub const REVIEW_STEP_POST_COMPLETION: &str = "post-completion";

/// The reviewer phase: every reviewer launched, driven and adjudicated.
pub const REVIEW_STEP_REVIEWERS: &str = "reviewers";

/// Archiving each reviewer's report out of its workspace.
pub const REVIEW_STEP_ARCHIVE: &str = "archive";

/// The teardown: releasing every resource the run allocated.
pub const REVIEW_STEP_DISPOSITION: &str = "disposition";

/// Every phase of a review run, in the order a run passes through them.
///
/// ## Why this exists as a set rather than as three booleans
///
/// It existed as three booleans (`review_run_owned_steps`, since deleted), and the
/// consequence was the defect
/// `milestones/2026-10-01-agentic-ux-improvements.milestones.org` M7 calls the
/// *status inversion*: a supervising agent read its run as finished while
/// `--loop smart` was resolving a reviewer conflict, and the report of
/// "finished" was wrong by the length of the resolution. A phase that nobody
/// wrote a boolean for was terminal **by omission** — the run's terminal state
/// was derived from the phases someone remembered, and the ones they did not
/// remember were silently treated as done.
///
/// A set fixes that structurally: a phase starts [`ReviewPhaseState::Pending`]
/// and the run is not finished while any phase is pending, so adding a phase
/// makes the run *less* finished rather than invisibly more.
///
/// The ordering of the variants is the run's own order, and
/// [`ReviewRunProgress::live_phase`] reports the first pending one, which is
/// what a reader is told while the run is going.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ReviewPhase {
    /// Launching, driving and adjudicating every reviewer.
    Reviewers,
    /// Bringing each reviewer's commits into the caller's repository.
    Collection,
    /// The coordinator merge onto `ah-review/<run-id>` — including, on a
    /// `--loop smart` run, the agent resolution of a conflict between
    /// reviewers. This is the phase the measured inversion happened in.
    Merge,
    /// `--merge-policy` / `--push-policy` work after the merge.
    PostCompletion,
    /// Copying each reviewer's report out of its workspace before the
    /// workspace stops existing.
    Archive,
    /// Releasing every resource the run allocated.
    Disposition,
}

impl ReviewPhase {
    /// How many phases there are. The ledger is an array of this length indexed
    /// by [`Self::index`], so a variant added without extending [`Self::all`]
    /// stops compiling.
    pub const COUNT: usize = 6;

    /// Every phase, in run order.
    #[must_use]
    pub const fn all() -> [Self; Self::COUNT] {
        [
            Self::Reviewers,
            Self::Collection,
            Self::Merge,
            Self::PostCompletion,
            Self::Archive,
            Self::Disposition,
        ]
    }

    /// The phase's substrate-chosen name, which is what the report, the
    /// `session.finished` summary and `ah session show` all print.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Reviewers => REVIEW_STEP_REVIEWERS,
            Self::Collection => REVIEW_STEP_COLLECTION,
            Self::Merge => REVIEW_STEP_MERGE,
            Self::PostCompletion => REVIEW_STEP_POST_COMPLETION,
            Self::Archive => REVIEW_STEP_ARCHIVE,
            Self::Disposition => REVIEW_STEP_DISPOSITION,
        }
    }

    /// What a reader is told while this phase is the live one.
    ///
    /// Phrased from the reader's position rather than the implementation's:
    /// "reviewers done, resolving conflicts" is the sentence M7's deliverable
    /// asks to be distinguishable from "finished", and a reader who is told
    /// only `merge` has to know what a coordinator merge is to get there.
    #[must_use]
    pub const fn description(self) -> &'static str {
        match self {
            Self::Reviewers => "reviewers working",
            Self::Collection => "reviewers done, collecting their commits",
            Self::Merge => "reviewers done, resolving conflicts",
            Self::PostCompletion => "merged, applying the completion policy",
            Self::Archive => "archiving the reviewers' reports",
            Self::Disposition => "releasing the run's resources",
        }
    }

    /// This phase's slot in the ledger.
    #[must_use]
    pub const fn index(self) -> usize {
        match self {
            Self::Reviewers => 0,
            Self::Collection => 1,
            Self::Merge => 2,
            Self::PostCompletion => 3,
            Self::Archive => 4,
            Self::Disposition => 5,
        }
    }
}

/// The reader-facing prose for a phase named by its string, for
/// [`crate::session_report`], which renders a phase it did not choose.
///
/// `None` for a phase this vocabulary does not know, so a report written by
/// some other unit renders its own phase name rather than being mislabelled.
#[must_use]
pub fn review_phase_description(phase: &str) -> Option<&'static str> {
    ReviewPhase::all()
        .into_iter()
        .find(|known| known.as_str() == phase)
        .map(ReviewPhase::description)
}

/// How one phase ended, or that it has not.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReviewPhaseState {
    /// Not reached yet, or still going. The run is **not** finished.
    #[default]
    Pending,
    /// Did what it was asked.
    Succeeded,
    /// Ended without doing it. The run failed, whatever its workers said.
    Failed,
}

/// What became of the resources a run allocated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewDisposition {
    /// Everything went back.
    Released,
    /// Kept on purpose (`--keep-workspaces`), so they were promoted to
    /// persistent resource intents and are no longer this run's to reclaim.
    /// The parent is not orphaning them.
    Kept,
    /// Not released, and nobody asked for that. The parent session stays
    /// **non-terminal**, because its row is the only thing that names the
    /// closure a reconciler would have to reach.
    Held,
}

impl ReviewDisposition {
    /// The word the report carries.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Released => "released",
            Self::Kept => "kept",
            Self::Held => "held",
        }
    }
}

/// One validation turn the run spent on one child.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewNudgeAttempt {
    /// Which child the attempts targeted.
    pub child: String,
    /// Reads-and-validates, including the first one.
    pub attempts: usize,
    /// Nudges delivered: `attempts - 1`.
    pub nudges_sent: usize,
    /// The budget they were spent against.
    pub budget: usize,
}

impl ReviewNudgeAttempt {
    /// What is left of the budget. Saturating, because a budget that was
    /// somehow overspent must report `0` rather than panic in a report writer.
    #[must_use]
    pub fn remaining(&self) -> usize {
        self.budget.saturating_sub(self.nudges_sent)
    }

    /// The projection both `ah session report` and `ah session show` read.
    #[must_use]
    pub fn to_report(&self) -> crate::session_report::ReportAttempts {
        crate::session_report::ReportAttempts {
            child: self.child.clone(),
            attempts: self.attempts,
            nudges_sent: self.nudges_sent,
            budget: self.budget,
            remaining: self.remaining(),
        }
    }
}

/// What a review run has resolved about itself: one state per
/// [`ReviewPhase`], plus the disposition of its resources.
///
/// ## The one derivation of "is this run finished"
///
/// [`Self::pending_phases`] is the answer, and it reads the whole phase set.
/// The run's session may not reach a terminal state while any phase is pending
/// — enforced in [`crate::run_sessions::RunSessions::finish_run_with_phases`],
/// which is the one method that writes the parent's status, for the same
/// reason the children ordering is enforced there rather than asked of each
/// caller.
#[derive(Debug, Clone)]
pub struct ReviewRunProgress {
    states: [ReviewPhaseState; ReviewPhase::COUNT],
    disposition: Option<ReviewDisposition>,
}

impl Default for ReviewRunProgress {
    fn default() -> Self {
        Self::new()
    }
}

impl ReviewRunProgress {
    /// A run that has resolved nothing: every phase pending.
    #[must_use]
    pub fn new() -> Self {
        Self {
            states: [ReviewPhaseState::Pending; ReviewPhase::COUNT],
            disposition: None,
        }
    }

    /// One phase's state.
    #[must_use]
    pub fn state(&self, phase: ReviewPhase) -> ReviewPhaseState {
        self.states[phase.index()]
    }

    /// Record how a phase ended.
    pub fn resolve(&mut self, phase: ReviewPhase, state: ReviewPhaseState) {
        self.states[phase.index()] = state;
    }

    /// What became of the run's resources, once the teardown has answered.
    pub fn dispose(&mut self, disposition: ReviewDisposition) {
        self.disposition = Some(disposition);
        // A teardown that could not release what it allocated is a phase that
        // failed, and the exit status already says so; `Held` is recorded
        // beside it rather than instead of it, so the report can state the
        // resource fact without the verdict having to carry it.
        self.resolve(
            ReviewPhase::Disposition,
            match disposition {
                ReviewDisposition::Released | ReviewDisposition::Kept => {
                    ReviewPhaseState::Succeeded
                }
                ReviewDisposition::Held => ReviewPhaseState::Failed,
            },
        );
    }

    /// The disposition, or `None` while the teardown has not answered.
    #[must_use]
    pub fn disposition(&self) -> Option<ReviewDisposition> {
        self.disposition
    }

    /// The first phase that has not resolved, which is the one a reader is told
    /// about while the run is going. `None` once every phase has.
    #[must_use]
    pub fn live_phase(&self) -> Option<ReviewPhase> {
        ReviewPhase::all()
            .into_iter()
            .find(|phase| self.state(*phase) == ReviewPhaseState::Pending)
    }

    /// Every phase that has not resolved, for the refusal message when a run
    /// tries to go terminal too early.
    #[must_use]
    pub fn pending_phases(&self) -> Vec<&'static str> {
        ReviewPhase::all()
            .into_iter()
            .filter(|phase| self.state(*phase) == ReviewPhaseState::Pending)
            .map(ReviewPhase::as_str)
            .collect()
    }

    /// The run-owned steps for
    /// [`FinishedRun::with_run_steps`](ah_notification_routing::FinishedRun::with_run_steps).
    ///
    /// The reviewer phase is emitted **only when its failure is not already in
    /// the workers' verdicts**, which `unexplained_reviewer_failure` decides.
    /// A reviewer that failed is already counted in
    /// `"3 reviewers, 2 passed, 1 failed"`, and naming the phase again would
    /// tell the reader nothing; a reviewer *phase* that failed with every
    /// verdict passing is the filed defect — a run that errored and published
    /// `succeeded` — and is exactly what [`RunStep`] exists for.
    ///
    /// A phase still pending contributes **no** step: see the arm below.
    #[must_use]
    pub fn run_steps(&self, unexplained_reviewer_failure: bool) -> Vec<RunStep> {
        ReviewPhase::all()
            .into_iter()
            .filter_map(|phase| {
                let state = self.state(phase);
                // The reviewer phase is the workers' own column of the
                // summary. It earns a step of its own only when it resolved in
                // a way no verdict explains, or when it has not resolved at
                // all.
                if phase == ReviewPhase::Reviewers
                    && state != ReviewPhaseState::Pending
                    && !unexplained_reviewer_failure
                {
                    return None;
                }
                match state {
                    ReviewPhaseState::Succeeded => Some(RunStep::succeeded(phase.as_str())),
                    ReviewPhaseState::Failed => Some(RunStep::failed(phase.as_str())),
                    // A phase that has not resolved is not a step that failed;
                    // it is a step with nothing to say yet, and `cancelled`
                    // would claim it was abandoned. What carries the
                    // non-terminality is [`Self::pending_phases`] naming it,
                    // which is the gate the parent's status is written behind.
                    ReviewPhaseState::Pending => None,
                }
            })
            .collect()
    }

    /// The progress a report carries, for
    /// [`crate::session_report::ReportProgress`].
    #[must_use]
    pub fn phase_name(&self) -> Option<&'static str> {
        self.live_phase().map(ReviewPhase::as_str)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_notification_routing::TerminalOutcome;

    /// Whether every phase has resolved — the gate
    /// `RunSessions::finish_run_with_phases` applies through
    /// [`ReviewRunProgress::pending_phases`].
    fn is_complete(progress: &ReviewRunProgress) -> bool {
        progress.pending_phases().is_empty()
    }

    /// The outcome the run's steps conjoin to, or `None` while a phase is
    /// pending: "how did this end" has no answer yet.
    fn outcome(progress: &ReviewRunProgress) -> Option<TerminalOutcome> {
        if !is_complete(progress) {
            return None;
        }
        Some(
            if ReviewPhase::all()
                .into_iter()
                .any(|phase| progress.state(phase) == ReviewPhaseState::Failed)
            {
                TerminalOutcome::Failed
            } else {
                TerminalOutcome::Succeeded
            },
        )
    }
    use ah_notification_routing::WorkerVerdict;
    use std::time::Duration;

    use ah_notification_routing::FinishedRun;

    /// The outcome derivation reads the **whole phase set**, so a phase that has
    /// not resolved makes the run non-terminal and a phase that errored makes it
    /// failed — whichever phase it is.
    ///
    /// ## What this is defending against, and why it is asserted over the set
    ///
    /// The measured defect
    /// (`milestones/2026-10-01-agentic-ux-improvements.milestones.org` M7,
    /// "Status inversion") is that a supervising agent read its run as finished
    /// while `--loop smart` was resolving a reviewer conflict, so "the report of
    /// 'finished' was wrong by the length of the resolution". The shape of that
    /// bug is a phase being **terminal by omission**: the run's state was
    /// derived from the parts someone had written a boolean for
    /// (`review_run_owned_steps`'s three), and the parts nobody had written one
    /// for were silently treated as done.
    ///
    /// So this asserts over `ReviewPhase::all()` rather than naming the
    /// conflict resolution: the property is "no phase is terminal by omission",
    /// and a cell that checked only the merge would pass for a seventh phase
    /// added next year. The exhaustive `match` below is the other half — a
    /// variant added to the enum without being added to `all()` stops this test
    /// compiling.
    ///
    /// @tag review
    /// @tag ah-cli
    /// @tag unit
    #[test]
    #[serial_test::parallel(env)]
    fn test_the_run_outcome_is_derived_from_every_phase_not_the_reviewer_phase() {
        // The phase set is complete and its indices are its positions, which is
        // what makes the ledger's array and `all()` the same vocabulary.
        assert_eq!(ReviewPhase::all().len(), ReviewPhase::COUNT);
        for (position, phase) in ReviewPhase::all().into_iter().enumerate() {
            assert_eq!(
                phase.index(),
                position,
                "{phase:?} must index its own slot, or the ledger reads another phase's state"
            );
            // Exhaustive on purpose: adding a variant without adding it to
            // `all()` fails to compile here rather than silently reducing the
            // set this test covers.
            match phase {
                ReviewPhase::Reviewers
                | ReviewPhase::Collection
                | ReviewPhase::Merge
                | ReviewPhase::PostCompletion
                | ReviewPhase::Archive
                | ReviewPhase::Disposition => {}
            }
            assert!(
                !phase.description().is_empty(),
                "{phase:?} must have something to tell a reader while it is live"
            );
        }

        // A run that has resolved nothing is not finished and has no outcome.
        // `None` rather than `Succeeded`: "how did this end" has no answer yet,
        // and answering it with a verdict is the inversion in one function.
        let fresh = ReviewRunProgress::new();
        assert!(
            !is_complete(&fresh),
            "a run that has done nothing is not finished"
        );
        assert_eq!(outcome(&fresh), None);
        assert_eq!(fresh.live_phase(), Some(ReviewPhase::Reviewers));
        assert_eq!(fresh.pending_phases().len(), ReviewPhase::COUNT);

        // ONE pending phase, in turn, over the whole set: the run is still not
        // finished, and it is that phase a reader is told about. This is the
        // cell that fails if a phase is terminal by omission.
        for pending in ReviewPhase::all() {
            let mut progress = ReviewRunProgress::new();
            for phase in ReviewPhase::all() {
                if phase != pending {
                    progress.resolve(phase, ReviewPhaseState::Succeeded);
                }
            }
            assert!(
                !is_complete(&progress),
                "{pending:?} is pending, so the run is not finished — which is what makes \
                 'reviewers done, resolving conflicts' different from 'finished'"
            );
            assert_eq!(
                outcome(&progress),
                None,
                "{pending:?} is pending, so the run has no outcome to publish"
            );
            assert_eq!(
                progress.live_phase(),
                Some(pending),
                "the phase a reader is told about is the one that has not resolved"
            );
            assert_eq!(progress.pending_phases(), vec![pending.as_str()]);
        }

        // ONE failed phase, in turn, over the whole set: the run IS finished
        // and it FAILED. An erroring phase fails the run whichever phase it is,
        // which is the half of the filed defect where a run errored and
        // published `succeeded`.
        for failing in ReviewPhase::all() {
            let mut progress = ReviewRunProgress::new();
            for phase in ReviewPhase::all() {
                progress.resolve(
                    phase,
                    if phase == failing {
                        ReviewPhaseState::Failed
                    } else {
                        ReviewPhaseState::Succeeded
                    },
                );
            }
            assert!(
                is_complete(&progress),
                "every phase resolved, so the run is finished"
            );
            assert_eq!(
                outcome(&progress),
                Some(TerminalOutcome::Failed),
                "{failing:?} failed, so the run failed"
            );
        }

        // And the premise of the two loops above: with every phase succeeded
        // the run is finished and succeeded, so neither loop's conclusion is
        // something that holds vacuously.
        let mut every_phase_succeeded = ReviewRunProgress::new();
        for phase in ReviewPhase::all() {
            every_phase_succeeded.resolve(phase, ReviewPhaseState::Succeeded);
        }
        assert!(is_complete(&every_phase_succeeded));
        assert_eq!(
            outcome(&every_phase_succeeded),
            Some(TerminalOutcome::Succeeded)
        );
        assert_eq!(every_phase_succeeded.live_phase(), None);

        // The reviewer phase is the one phase whose failure the workers'
        // verdicts may already carry, and the steps it contributes say so.
        // Without `unexplained`, a reviewer that failed is reported once (in
        // the tally) rather than twice; with it, the phase earns a step, which
        // is the clause that makes the filed defect's run read `failed`.
        let mut reviewers_failed = ReviewRunProgress::new();
        for phase in ReviewPhase::all() {
            reviewers_failed.resolve(
                phase,
                if phase == ReviewPhase::Reviewers {
                    ReviewPhaseState::Failed
                } else {
                    ReviewPhaseState::Succeeded
                },
            );
        }
        let explained = reviewers_failed.run_steps(false);
        assert!(
            !explained.iter().any(|step| step.name == REVIEW_STEP_REVIEWERS),
            "a reviewer failure the tally already states earns no second line: {explained:?}"
        );
        let unexplained = reviewers_failed.run_steps(true);
        let reviewer_step = unexplained
            .iter()
            .find(|step| step.name == REVIEW_STEP_REVIEWERS)
            .expect("a reviewer phase that failed with every verdict passing is a run step");
        assert_eq!(reviewer_step.outcome, TerminalOutcome::Failed);
        // Folded onto a roll-up in which every worker passed, the step is what
        // turns the published outcome from `succeeded` into `failed` — the
        // filed defect, in the one function that decides it.
        let published = FinishedRun::fan_out(
            "m7-run",
            "review",
            "reviewers",
            vec![
                WorkerVerdict::new("security", TerminalOutcome::Succeeded),
                WorkerVerdict::new("idioms", TerminalOutcome::Succeeded),
            ],
            Duration::from_secs(8460),
        );
        assert_eq!(
            published.outcome,
            TerminalOutcome::Succeeded,
            "the premise: rolled up from verdicts alone, this run reads succeeded"
        );
        assert_eq!(
            published.clone().with_run_steps(unexplained.clone()).outcome,
            TerminalOutcome::Failed,
            "and with the reviewer phase folded in it reads failed, which is what the exit \
             status already said"
        );
        assert_eq!(
            published.with_run_steps(explained).outcome,
            TerminalOutcome::Succeeded,
            "while a reviewer failure the verdicts explain does not fail a run whose \
             verdicts all passed — there is no such run, and inventing one would make \
             every ordinary failure report a phantom phase"
        );

        // A pending phase contributes NO step, rather than a cancelled one: it
        // did not happen *yet*, and `cancelled` would claim it was abandoned.
        // The non-terminality is carried by `outcome()` answering `None`.
        let mut mid_run = ReviewRunProgress::new();
        mid_run.resolve(ReviewPhase::Reviewers, ReviewPhaseState::Succeeded);
        mid_run.resolve(ReviewPhase::Collection, ReviewPhaseState::Succeeded);
        let mid_steps = mid_run.run_steps(false);
        assert_eq!(
            mid_steps.iter().map(|step| step.name.as_str()).collect::<Vec<_>>(),
            vec![REVIEW_STEP_COLLECTION],
            "only the phases that resolved, and not the reviewer phase the tally covers: \
             {mid_steps:?}"
        );

        // The disposition is the last phase, and its three answers are three
        // different facts. Only one of them fails the run, and it is the one
        // the exit status already fails on.
        for (disposition, expected) in [
            (ReviewDisposition::Released, TerminalOutcome::Succeeded),
            (ReviewDisposition::Kept, TerminalOutcome::Succeeded),
            (ReviewDisposition::Held, TerminalOutcome::Failed),
        ] {
            let mut progress = ReviewRunProgress::new();
            for phase in ReviewPhase::all() {
                progress.resolve(phase, ReviewPhaseState::Succeeded);
            }
            assert_eq!(
                progress.disposition(),
                None,
                "the premise: nothing disposed yet"
            );
            progress.dispose(disposition);
            assert_eq!(progress.disposition(), Some(disposition));
            assert!(is_complete(&progress));
            assert_eq!(
                outcome(&progress),
                Some(expected),
                "{disposition:?} must read as {expected:?}: a review that succeeded while its \
                 workspaces were kept on purpose did succeed, and one that could not release \
                 them exits non-zero, so the published outcome has to agree with that"
            );
        }
    }

    /// The run record carries the nudges sent, the budget left and the child
    /// each attempt targeted, and **both** reader-facing projections read it.
    ///
    /// ## Why the ledger rather than the gate's return value
    ///
    /// The run that motivated this spent 2h21m and made four attempts, and the
    /// only trace of either was a line on stderr. A count that lives in a
    /// `println!` leaves `ah session report` and `ah session show` nothing to
    /// agree on, which is this entry's own failure condition. So the gate writes
    /// one ledger, the report is assembled from it, and `show` renders the same
    /// stored record — two projections of one source rather than two counts.
    ///
    /// @tag review
    /// @tag ah-cli
    /// @tag unit
    #[test]
    #[serial_test::parallel(env)]
    fn test_attempt_counts_and_the_remaining_budget_are_carried_on_the_run_record() {
        // Three children, costing three different things: one that exhausted
        // the budget, one that needed a single nudge, and one that got it right
        // first time. The third is the one that proves the record is per-child
        // rather than a total. The ledger that accumulates these — one entry
        // per child, replaced rather than summed when a child is re-gated —
        // is the loop's (`ah-lib/loops/review-fan-out.ts`, pinned by
        // `ah-lib/tests/review-fan-out.test.ts`); what is pinned here is that
        // the record it hands over reaches both reader-facing projections.
        let attempt = |child: &str, attempts: usize, nudges_sent: usize| ReviewNudgeAttempt {
            child: child.to_string(),
            attempts,
            nudges_sent,
            budget: 3,
        };
        // `idioms` as it stands after being gated twice — the ledger replaced
        // its first entry (2 attempts, 1 nudge) rather than adding to it.
        let recorded = [
            attempt("security-injection", 4, 3),
            attempt("idioms", 3, 2),
            attempt("goal-adherence", 1, 0),
        ];
        assert_eq!(
            recorded[0].remaining(),
            0,
            "a child that spent the whole budget reports nothing left of it"
        );
        assert_eq!(recorded[1].remaining(), 1);
        assert_eq!(recorded[2].remaining(), 3);

        // PROJECTION ONE: the stored report, written by the production writer
        // into a real store and read back through the production reader, so
        // what is asserted is the document `ah session report` renders.
        let store = tempfile::tempdir().expect("tempdir");
        let run = FinishedRun::fan_out(
            "m7-attempts",
            "review",
            "reviewers",
            vec![
                WorkerVerdict::new("security-injection", TerminalOutcome::Succeeded),
                WorkerVerdict::new("idioms", TerminalOutcome::Succeeded),
                WorkerVerdict::new("goal-adherence", TerminalOutcome::Succeeded),
            ],
            Duration::from_secs(8460),
        );
        let attempts: Vec<_> = recorded.iter().map(ReviewNudgeAttempt::to_report).collect();
        crate::session_report::finish_report_with_progress(
            store.path(),
            &run,
            &std::collections::BTreeMap::new(),
            &[],
            Some("smart"),
            None,
            &crate::session_report::ReportProgress {
                phase: None,
                disposition: Some(ReviewDisposition::Released.as_str()),
                attempts: &attempts,
                failure: None,
                conclusion: None,
                ..Default::default()
            },
        )
        .expect("store the run's report");
        let loaded = crate::session_report::load_report(store.path(), "m7-attempts")
            .expect("read the report back the way `ah session report` does");
        assert_eq!(
            loaded.attempts.len(),
            3,
            "the report carries one entry per gated child: {:?}",
            loaded.attempts
        );
        let exhausted = loaded
            .attempts
            .iter()
            .find(|entry| entry.child == "security-injection")
            .expect("the child that exhausted its budget is named");
        assert_eq!(exhausted.attempts, 4);
        assert_eq!(exhausted.nudges_sent, 3);
        assert_eq!(exhausted.budget, 3);
        assert_eq!(exhausted.remaining, 0);

        // And it reaches the rendered output rather than only the JSON: a field
        // nobody prints is a field a caller does not have.
        let rendered = crate::session_report::render(&loaded, false, false);
        assert!(
            rendered.contains("retries:"),
            "the concise default names the retries, because a caller that needs a flag to \
             see them is the caller who cannot tell a slow reviewer from a retried one: \
             {rendered}"
        );
        assert!(
            rendered.contains("security-injection: 4 attempts, 3 of 3 nudges sent, 0 left"),
            "with the child, the attempts, the nudges and what is left of the budget: \
             {rendered}"
        );
        assert!(
            !rendered.contains("goal-adherence"),
            "and NOT the children that needed no nudge — a line naming every child trains \
             a reader to skip it: {rendered}"
        );

        // PROJECTION TWO: `ah session show`, from the same stored record.
        let shown = crate::session_cmd::format_session_run_progress(&loaded);
        assert!(
            shown.contains("Retries:   security-injection: 4 attempts, 3 of 3 nudges sent, 0 left"),
            "`show` reports the same counts from the same record: {shown}"
        );
        assert!(
            shown.contains("Resources: released"),
            "and the run's resource disposition, which is the other half of the filed \
             issue: {shown}"
        );
        assert!(
            !shown.contains("goal-adherence"),
            "and `show` filters the children that needed no nudge exactly as the report \
             does — the two surfaces are projections of one record, so a child that is \
             worth a line on one is worth a line on the other and a child that is not is \
             not: {shown}"
        );

        // A live run: the phase is legible on both surfaces, and "finished" is
        // not what either says. This is the pair of lines that distinguishes
        // "reviewers done, resolving conflicts" from "finished".
        //
        // Written the way production writes a live report — `start_report` at
        // spawn and `record_report_progress` at each phase boundary — rather
        // than through a writer of its own, so what is asserted is the document
        // `ah review` really produces. A second live-report writer existed here
        // for one revision and was removed for exactly this reason: it was
        // reachable only from this test, so the branch it exercised was not the
        // branch production took.
        let live_store = tempfile::tempdir().expect("tempdir");
        crate::session_report::start_report(
            live_store.path(),
            "m7-live",
            "review",
            "reviewers",
            &["security-injection".to_string(), "idioms".to_string()],
            &std::collections::BTreeMap::new(),
            &[],
        )
        .expect("start the live run's report");
        crate::session_report::record_report_progress(
            live_store.path(),
            "m7-live",
            &crate::session_report::ReportProgress {
                phase: Some(ReviewPhase::Merge.as_str()),
                disposition: None,
                attempts: &attempts,
                failure: None,
                conclusion: None,
                ..Default::default()
            },
        )
        .expect("record the live phase");
        let live = crate::session_report::load_report(live_store.path(), "m7-live")
            .expect("read the live report back");
        assert_eq!(live.state, crate::session_report::ReportState::Running);
        assert_eq!(
            live.outcome, None,
            "a run that has not finished states no outcome"
        );
        let live_verdict = live.verdict();
        assert!(
            live_verdict.contains(
                "review m7-live running (phase merge — reviewers done, resolving conflicts)"
            ),
            "the live verdict says which phase, in the reader's words: {live_verdict}"
        );
        assert!(
            !live_verdict.contains("succeeded"),
            "and never the outcome of a run that has not finished: {live_verdict}"
        );
        let live_shown = crate::session_cmd::format_session_run_progress(&live);
        assert!(
            live_shown.contains("Phase:     merge (reviewers done, resolving conflicts)"),
            "`show` says the same thing: {live_shown}"
        );
        // And the retry counts are on the LIVE report, not only on the finished
        // one. This is the window in which they are worth the most: a caller
        // deciding whether to keep waiting needs "this child has already been
        // nudged three times and the budget is gone" while the run is still
        // going, which is precisely when the finished report does not exist.
        // `record_report_progress` is the only writer that can put them there,
        // and with its `attempts` write removed every other cell in the
        // campaign stayed green.
        assert_eq!(
            live.attempts.len(),
            3,
            "the live report carries the record as it stands: {:?}",
            live.attempts
        );
        assert!(
            live_shown
                .contains("Retries:   security-injection: 4 attempts, 3 of 3 nudges sent, 0 left"),
            "`show` names them while the run is live: {live_shown}"
        );
        let live_rendered = crate::session_report::render(&live, false, false);
        assert!(
            live_rendered.contains("retries: 5 nudges across 2 reviewers")
                && live_rendered
                    .contains("security-injection: 4 attempts, 3 of 3 nudges sent, 0 left"),
            "and so does `ah session report`, in its concise default, on a run that has \
             not finished: {live_rendered}"
        );
    }
}
