// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![allow(clippy::disallowed_methods)] // the review commands narrate themselves on stdout

//! `ah review milestone <ID> [FILE]` — the integrity and completion gate that
//! closes a milestone.

use super::ReviewMilestoneArgs;
use ah_lib_loader::AhLib;
use anyhow::Context as _;

/// `ah review milestone <ID> [FILE]`: run the integrity + completion gate for a
/// milestone and, on pass, close it (flip `:status:` to `completed`) and
/// record the passed review as `:review: passed <date> by <who>`, from which
/// the AREQ ledger computes the `reviewed` stage separately from
/// `implemented` (`specs/Manager-Agent.md` FM-AREQ42; operator decision,
/// 2026-11-24).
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
    let plan = crate::milestone::resolve_milestone_file(args.file.as_deref(), &repo_root)?;
    let record = review_record(
        chrono::Utc::now().date_naive(),
        &reviewer(args.reviewer.as_deref()),
    );
    crate::milestone::set_milestone_property_on_disk(&plan, &args.id, "review", &record)
        .with_context(|| {
            format!(
                "milestone {} closed, but its passed review could not be recorded",
                args.id
            )
        })?;
    println!(
        "\nReview passed: milestone {} closed via the completion gate (:review: {record}).",
        args.id
    );
    Ok(())
}

/// The `:review:` value of a review that passed on `date`, by `who`.
fn review_record(date: chrono::NaiveDate, who: &str) -> String {
    format!("passed {} by {who}", date.format("%Y-%m-%d"))
}

/// Who reviewed: `flag` when given, else the running session
/// (`AH_SESSION_ID`), else the operating-system user, else `unknown`. Blank
/// values are skipped; whitespace inside one is kept to one line.
fn reviewer(flag: Option<&str>) -> String {
    let from_env = |name: &str| std::env::var(name).ok();
    [
        flag.map(str::to_string),
        from_env("AH_SESSION_ID"),
        from_env("USER"),
        from_env("USERNAME"),
    ]
    .into_iter()
    .flatten()
    .map(|who| who.split_whitespace().collect::<Vec<_>>().join(" "))
    .find(|who| !who.is_empty())
    .unwrap_or_else(|| "unknown".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_passed_review_is_recorded_with_its_date_and_reviewer() {
        let date = chrono::NaiveDate::from_ymd_opt(2026, 11, 24).expect("a date");
        assert_eq!(
            review_record(date, "reviewer-1"),
            "passed 2026-11-24 by reviewer-1"
        );
    }

    #[test]
    fn the_reviewer_flag_wins_and_is_kept_to_one_line() {
        assert_eq!(reviewer(Some("  an  operator\n")), "an operator");
    }
}
