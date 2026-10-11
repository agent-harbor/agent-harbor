// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The steps of a review run whose reviewers all passed and whose collection,
//! merge and completion succeeded or failed as given — built
//! through the run's own phase ledger (`ah_cli::review::ReviewRunProgress`),
//! the one derivation of a run's steps, for cells that have the three
//! predicates and nothing else.

use ah_cli::review::{ReviewDisposition, ReviewPhase, ReviewPhaseState, ReviewRunProgress};
use ah_notification_routing::RunStep;

pub fn review_run_steps_for(
    collection_failed: bool,
    merge_failed: bool,
    post_completion_failed: bool,
) -> Vec<RunStep> {
    let resolved = |failed: bool| {
        if failed {
            ReviewPhaseState::Failed
        } else {
            ReviewPhaseState::Succeeded
        }
    };
    let mut progress = ReviewRunProgress::new();
    progress.resolve(ReviewPhase::Reviewers, ReviewPhaseState::Succeeded);
    progress.resolve(ReviewPhase::Collection, resolved(collection_failed));
    progress.resolve(ReviewPhase::Merge, resolved(merge_failed));
    progress.resolve(
        ReviewPhase::PostCompletion,
        resolved(post_completion_failed),
    );
    progress.resolve(ReviewPhase::Archive, ReviewPhaseState::Succeeded);
    progress.dispose(ReviewDisposition::Released);
    // `false`: a caller with three booleans cannot say the reviewer phase
    // failed for a reason no verdict carries.
    progress.run_steps(false)
}
