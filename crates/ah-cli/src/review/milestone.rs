// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![allow(clippy::disallowed_methods)] // the review commands narrate themselves on stdout

//! `ah review milestone <ID> [FILE]` — the integrity and completion gate that
//! closes a milestone.

use super::ReviewMilestoneArgs;

use super::subject::*;

/// `ah review milestone <ID> [FILE]`: run the integrity + completion gate for a
/// milestone and, on pass, close it (flip `:status:` to `completed`).
///
/// This delegates to the same `ah milestone complete` check-then-close logic so
/// the gate lives in exactly one place; `ah review` is the outer loop's single
/// close step (implement → review), never a hand-edit of `:status:`.
pub(crate) async fn review_milestone(args: ReviewMilestoneArgs) -> anyhow::Result<()> {
    let repo_root = git_repo_root()
        .unwrap_or_else(|_| std::env::current_dir().expect("cannot determine current directory"));
    println!(
        "Reviewing milestone {} (integrity + completion gate)...\n",
        args.id
    );
    crate::milestone::complete_milestone(
        &args.id,
        args.file.as_deref(),
        &repo_root,
        args.run_tests,
    )
    .await
    .map_err(|e| {
        // Make the "review did not pass, status unchanged" contract explicit.
        anyhow::anyhow!(
            "review of milestone {} did not pass; status left unchanged: {e}",
            args.id
        )
    })?;
    println!(
        "\nReview passed: milestone {} closed via the completion gate.",
        args.id
    );
    Ok(())
}
