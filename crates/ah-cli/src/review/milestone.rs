// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![allow(clippy::disallowed_methods)] // the review commands narrate themselves on stdout

//! `ah review milestone <ID> [FILE]` — the integrity and completion gate that
//! closes a milestone.

use super::ReviewMilestoneArgs;
use ah_lib_loader::AhLib;
use anyhow::Context as _;

/// `ah review milestone <ID> [FILE]`: run the integrity + completion gate for a
/// milestone and, on pass, close it (flip `:status:` to `completed`).
///
/// This delegates to the same `ah milestone complete` check-then-close logic so
/// the gate lives in exactly one place; `ah review` is the outer loop's single
/// close step (implement → review), never a hand-edit of `:status:`.
///
/// `ah_lib` is the invocation's ah-lib chain; the structural-lint gate lints
/// through it, as `ah milestone complete` does.
pub(crate) async fn review_milestone(
    args: ReviewMilestoneArgs,
    config: &crate::config::Config,
    ah_lib: &AhLib,
) -> anyhow::Result<()> {
    // A checkout whose `.git` Git cannot open is refused, not resolved to the
    // enclosing repository (`specs/CLI/review.md` § "WHAT A RUN REPORTS ABOUT
    // ITSELF"); a directory outside any repository gates its own milestones.
    let cwd = std::env::current_dir()
        .and_then(|cwd| cwd.canonicalize())
        .context("failed to resolve the review's working directory")?;
    let repo_root = ah_core::repository_isolation::usable_worktree(&cwd)
        .context("refusing to review this checkout")?
        .unwrap_or(cwd);
    println!(
        "Reviewing milestone {} (integrity + completion gate)...\n",
        args.id
    );
    crate::milestone::complete_milestone(
        &args.id,
        args.file.as_deref(),
        &repo_root,
        args.run_tests,
        &config.milestones().cloned().unwrap_or_default(),
        &crate::lint::LintContext::new(
            &repo_root,
            ah_lib.clone(),
            &crate::lint::configured_journal_dirs(config),
        ),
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
