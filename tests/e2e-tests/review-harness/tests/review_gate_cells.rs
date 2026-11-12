// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Higher-layer end-to-end cells for the review system.
//!
//! The first group exercises the entire reviewer-commit and hallucination
//! pipeline on the wire format the production reviewer produces — a JSON
//! report sitting next to a real git history — without spinning up the
//! `ah review` campaign coordinator. The campaign coordinator's per-
//! reviewer launch path is already pinned by the Layer-1 unit tests added
//! in commits `15343ed86`, `de1606e53`, and `93827d961`; that group's job
//! is to prove that an end-to-end "claude wrote a report and committed"
//! hand-off passes the same validators when staged via the documented
//! schema.
//!
//! The M7 group at the bottom of this file **does** spin up the coordinator,
//! and says why where it sits: what it is about is not a validator's verdict
//! but what the run reports about a reviewer the validators kept rejecting —
//! its retry counts, its outcome and its resource disposition — and that is a
//! property of where in `ah review`'s control flow the bookkeeping sits rather
//! than of any function.

use ah_process_output::ReliableOutput;
use anyhow::{Context, Result};
use ci_skip_tracker::skip_in_ci_result;
use serde_json::json;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

/// Path to the `fake-claude-reviewer` shim, set by Cargo for this test bin.
fn fake_claude_bin() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_BIN_EXE_fake-claude-reviewer"))
}

/// Build a tempdir-backed git repo with one seed commit and return the path.
fn seed_repo() -> Result<TempDir> {
    let dir = TempDir::new().context("tempdir")?;
    let path = dir.path();
    run_git(path, &["init", "-q"])?;
    run_git(path, &["config", "user.email", "fake-claude@test.invalid"])?;
    run_git(path, &["config", "user.name", "Fake Claude"])?;
    run_git(path, &["config", "commit.gpgsign", "false"])?;
    std::fs::create_dir_all(path.join("src"))?;
    std::fs::write(path.join("src").join("seed.rs"), "// seed\n")?;
    run_git(path, &["add", "."])?;
    run_git(path, &["commit", "-q", "-m", "seed"])?;
    Ok(dir)
}

fn run_git(cwd: &Path, args: &[&str]) -> Result<()> {
    let out = Command::new("git").arg("-C").arg(cwd).args(args).reliable_output()?;
    if !out.status.success() {
        anyhow::bail!(
            "git {args:?} in {} failed: {}",
            cwd.display(),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    Ok(())
}

/// Run the fake-claude shim in `cwd` with the given behaviour and report
/// path. The shim writes the report and (for success / hallucination)
/// commits in `cwd`. Returns the report's JSON payload after the shim
/// exits.
fn drive_fake_claude(
    cwd: &Path,
    behavior: &str,
    report_path: &Path,
    prompt_body: &str,
) -> Result<serde_json::Value> {
    // The real ah-cli launcher prepends `--` between flags and the prompt
    // (commit `3442b3712`), so we mirror that here for fidelity.
    let status = Command::new(fake_claude_bin())
        .arg("--print")
        .arg("--")
        .arg(prompt_body)
        .current_dir(cwd)
        .env("FAKE_CLAUDE_BEHAVIOR", behavior)
        .env("FAKE_CLAUDE_REPORT_PATH", report_path)
        .status()
        .context("spawn fake-claude-reviewer")?;
    anyhow::ensure!(
        status.success(),
        "fake-claude-reviewer exited {status} for behaviour={behavior:?}"
    );
    let body = std::fs::read_to_string(report_path)
        .with_context(|| format!("read report {}", report_path.display()))?;
    serde_json::from_str(&body).with_context(|| format!("parse report {}", report_path.display()))
}

/// Compute `git diff --name-only <base>..HEAD` for the workspace, mirroring
/// what `validateWorkspaceChangedPathsForFixes` (`ah-lib/loops/review-gates.ts`) would do.
fn diff_names(cwd: &Path, base: &str) -> Result<Vec<String>> {
    let out = Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(["diff", "--name-only", &format!("{base}..HEAD")])
        .reliable_output()?;
    anyhow::ensure!(out.status.success(), "git diff failed");
    Ok(String::from_utf8(out.stdout)?.lines().map(|s| s.to_string()).collect())
}

/// Return the current `HEAD` short SHA.
fn head_sha(cwd: &Path) -> Result<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(["rev-parse", "HEAD"])
        .reliable_output()?;
    anyhow::ensure!(out.status.success(), "git rev-parse failed");
    Ok(String::from_utf8(out.stdout)?.trim().to_string())
}

/// Happy path: shim commits AND writes a passing report whose claimed path
/// matches the workspace diff. Both guards should pass.
#[test]
fn success_cell_commits_and_report_matches_diff() -> Result<()> {
    skip_in_ci_result!("fake-claude-reviewer requires a real git binary");
    let repo = seed_repo()?;
    let base = head_sha(repo.path())?;
    let report = repo.path().join("ah-review.json");

    let body = drive_fake_claude(
        repo.path(),
        "success",
        &report,
        "Please review the codebase. \
         Write the JSON report to ah-review.json.",
    )?;

    // The shim must have produced a `verdict: pass` report.
    assert_eq!(body.get("verdict").and_then(|v| v.as_str()), Some("pass"));

    // The fix-without-commit guard's invariant: HEAD must have advanced
    // past `base` since the shim claims a fix in `fixes_applied`.
    let head = head_sha(repo.path())?;
    assert_ne!(head, base, "success cell must commit; HEAD did not advance");

    // The hallucination guard's invariant: every claimed path must appear
    // in the diff.
    let names = diff_names(repo.path(), &base)?;
    let fixes = body["fixes_applied"].as_array().expect("fixes_applied array");
    for fix in fixes {
        let claimed = fix["path"].as_str().expect("path string");
        assert!(
            names.iter().any(|n| n == claimed),
            "success cell claim {claimed:?} not in diff {names:?}"
        );
    }
    Ok(())
}

/// Missing-commit cell: shim writes a file but does NOT commit, then claims
/// a fix. The diff (base..HEAD) is empty, but the worktree dirties.
/// `validateWorkspaceHasCommitForFixes` (`ah-lib/loops/review-gates.ts`) checks `git log <base>..HEAD`
/// which is empty here, so the gate must reject.
#[test]
fn missing_commit_cell_leaves_head_untouched_despite_fix_claim() -> Result<()> {
    skip_in_ci_result!("fake-claude-reviewer requires a real git binary");
    let repo = seed_repo()?;
    let base = head_sha(repo.path())?;
    let report = repo.path().join("ah-review.json");

    let body = drive_fake_claude(
        repo.path(),
        "missing-commit",
        &report,
        "Please review and commit. Report to ah-review.json.",
    )?;

    assert!(
        !body["fixes_applied"].as_array().unwrap().is_empty(),
        "missing-commit cell still claims fixes"
    );
    let head = head_sha(repo.path())?;
    assert_eq!(
        head, base,
        "missing-commit cell must NOT advance HEAD; the gate uses this to nudge"
    );
    Ok(())
}

/// Hallucination cell: shim commits a real edit at `src/real_edit.rs` but
/// the report claims `src/never_touched.rs`. The fix-without-commit guard
/// passes (a commit DID happen), but the hallucination guard must reject.
#[test]
fn hallucination_cell_commits_but_report_lists_untouched_path() -> Result<()> {
    skip_in_ci_result!("fake-claude-reviewer requires a real git binary");
    let repo = seed_repo()?;
    let base = head_sha(repo.path())?;
    let report = repo.path().join("ah-review.json");

    let body = drive_fake_claude(
        repo.path(),
        "hallucination",
        &report,
        "Please review. Report to ah-review.json.",
    )?;

    // HEAD advanced (real commit) so the commit guard would pass.
    assert_ne!(head_sha(repo.path())?, base);
    // But the claimed path is NOT in the diff — hallucination guard must
    // reject this report.
    let names = diff_names(repo.path(), &base)?;
    let claimed_paths: Vec<_> = body["fixes_applied"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["path"].as_str().unwrap())
        .collect();
    for claim in &claimed_paths {
        assert!(
            !names.iter().any(|n| n == claim),
            "hallucination cell must claim a path NOT in diff; \
             got claim={claim:?} present in diff {names:?}"
        );
    }
    Ok(())
}

/// Sanity: the shim refuses to start when behaviour is unknown. Catches
/// silent typos in future cells.
#[test]
fn shim_rejects_unknown_behavior() -> Result<()> {
    let repo = seed_repo()?;
    let report = repo.path().join("ah-review.json");
    let status = Command::new(fake_claude_bin())
        .arg("--print")
        .arg("--")
        .arg("ignored")
        .current_dir(repo.path())
        .env("FAKE_CLAUDE_BEHAVIOR", "bogus")
        .env("FAKE_CLAUDE_REPORT_PATH", &report)
        .status()?;
    assert!(
        !status.success(),
        "shim must reject FAKE_CLAUDE_BEHAVIOR=bogus"
    );
    Ok(())
}

/// Sanity: the shim's report passes JSON schema parse on success. Mirrors
/// the schema-conformance check `readReviewReport` (`ah-lib/loops/review-gates.ts`) performs in
/// production.
#[test]
fn success_report_parses_as_review_schema() -> Result<()> {
    skip_in_ci_result!("fake-claude-reviewer requires a real git binary");
    let repo = seed_repo()?;
    let report = repo.path().join("ah-review.json");
    drive_fake_claude(repo.path(), "success", &report, "ignored")?;
    let raw = std::fs::read_to_string(&report)?;
    let parsed: serde_json::Value = serde_json::from_str(&raw)?;
    for key in &[
        "summary",
        "fixes_applied",
        "blocking_issues",
        "warnings",
        "verdict",
    ] {
        assert!(
            parsed.get(*key).is_some(),
            "report missing required key {key:?} in {:?}",
            parsed
        );
    }
    assert_eq!(parsed["verdict"], json!("pass"));
    Ok(())
}

// ---------------------------------------------------------------------------
// M7: a run tells the truth about its own outcome, including its retries
// ---------------------------------------------------------------------------
//
// The cells above drive the shim's file-system effects directly, which is the
// right layer for "would the validators accept this report". The two below
// drive the whole `ah review` command with the shim behind the production
// `AH_CLAUDE_BINARY` override, because what they are about is not a validator:
// it is what the coordinator reports about a reviewer the validators kept
// rejecting, and that is a property of where in a 20,000-line command the
// bookkeeping sits.
//
// The filed defect
// (`issues/2026-09-30-a-run-reports-success-while-erroring-and-leaving-its-session-unfinished.org`)
// had precisely this shape and no narrower cell could see it: three reviewers
// with passing reports on disk, so the roll-up from verdicts was honest and
// complete, and the error the process exited with — a nudge that could not be
// delivered — reached neither the stored report nor the published
// `session.finished`.

/// The reviewer both M7 cells fan out to.
///
/// One, because every claim here is about the run relative to itself — its exit
/// status, its report and its event — rather than about one child relative to
/// another, and one reviewer keeps three nudged relaunches of the real launcher
/// out of the suite twice over.
const M7_REVIEWER: &str = "security";

/// What `ah review` exited with, what its report says, and what it published,
/// read back the way a caller reads them.
struct ThreeViews {
    exit_code: Option<i32>,
    report: serde_json::Value,
    /// Every `session.finished` row for this run's subject, as
    /// `(summary, severity)`.
    finished_events: Vec<(String, String)>,
    hint: String,
}

/// Read the three views of one finished run.
fn three_views(result: &review_harness::review_run::ScriptedReviewResult) -> Result<ThreeViews> {
    let report_path = result.reports_dir.join(format!("{}.json", result.run_id));
    let encoded = std::fs::read_to_string(&report_path).with_context(|| {
        format!(
            "the run must have stored a report at {} — `ah session report` is the single \
             advertised interface and it has to answer",
            report_path.display()
        )
    })?;
    let report: serde_json::Value =
        serde_json::from_str(&encoded).context("the stored report must be JSON")?;

    let runtime = tokio::runtime::Runtime::new().context("a runtime to read the event queue")?;
    let finished_events = runtime.block_on(async {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect(&format!("sqlite:{}", result.ledger.display()))
            .await
            .context("open the ledger's event queue")?;
        // `correlation_id` IS the subject id for `session.finished`
        // (`AgentSessionProducers::publish_finished` sets
        // `.with_correlation_id(&run.subject_id)`), and `retracted` is excluded
        // because a retraction is appended as a row rather than deleted.
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT summary, severity FROM agent_session_events \
             WHERE correlation_id = ? AND kind = 'session.finished' AND retracted = 0 \
             ORDER BY id",
        )
        .bind(&result.run_id)
        .fetch_all(&pool)
        .await
        .context("read agent_session_events")?;
        Ok::<_, anyhow::Error>(rows)
    })?;

    Ok(ThreeViews {
        exit_code: result.output.status.code(),
        report,
        finished_events,
        hint: review_harness::review_run::log_hint(&result.log),
    })
}

/// A run that errors does not report success: the exit status, the published
/// `session.finished` and the stored report all say it failed.
///
/// ## The defect, quoted
///
/// `issues/2026-09-30-a-run-reports-success-while-erroring-and-leaving-its-session-unfinished.org`:
///
/// ```text
/// $ ah session report 88759081-…
/// review 88759081-… succeeded: 3 reviewers, 3 passed, 0 failed after 2h21m; …
/// next: nothing — every reviewer passed
/// ```
///
/// …while the last line the run printed was
/// `Error: security-injection: failed to deliver schema-validation nudge …`.
///
/// ## Why this shape of run and not a simpler failure
///
/// Because the defect is not "a failing run reports success" in general — a run
/// whose reviewer failed has always reported `failed`, because the failure is in
/// the tally. It is specifically a run whose **reviewers all passed** and whose
/// reviewer *phase* errored anyway, which is the one case the roll-up from
/// verdicts cannot see. The shim's `missing-commit` script produces exactly
/// that: a report with `verdict: pass` and an exit status of 0, over a workspace
/// with no commit, so the fix-without-commit guard rejects it on every turn, the
/// gate exhausts its budget, and the run errors with every verdict passing.
///
/// The premise is asserted before the conclusion: the tally really does show
/// every reviewer passing. Without that this cell would pass for an ordinary
/// failing run and prove nothing.
///
/// @tag review
/// @tag ah-cli
/// @tag e2e
#[test]
fn test_a_run_that_errors_does_not_report_success() -> Result<()> {
    skip_in_ci_result!("drives the real ah review launcher and a real git binary");
    let result = review_harness::review_run::run_scripted_review(
        &review_harness::review_run::ScriptedReviewOptions {
            test_name: "m7-a-run-that-errors-does-not-report-success",
            run_dir_name: "m7errors",
            reviewers: &[M7_REVIEWER],
            jobs: 1,
            agent_binary: &fake_claude_bin(),
            behavior: review_harness::behavior::MISSING_COMMIT,
            working_copy: "worktree",
            pin_report_path: false,
            keep_workspaces: false,
            fail_the_archive: false,
        },
    )?;
    let views = three_views(&result)?;
    let hint = &views.hint;

    // THE PREMISE: every reviewer passed. This is what makes the three views
    // able to disagree at all — a roll-up from verdicts alone reads `succeeded`
    // here, which is precisely the filed defect.
    let tally = &views.report["tally"];
    anyhow::ensure!(
        tally["workers"] == serde_json::json!(1)
            && tally["succeeded"] == serde_json::json!(1)
            && tally["failed"] == serde_json::json!(0)
            && tally["cancelled"] == serde_json::json!(0),
        "the premise of this cell is a run whose reviewers all PASSED while the run itself \
         errored; the tally reads {tally}, so whatever this run failed at is something a \
         verdict already carried and the cell is not about it.\n{hint}"
    );
    anyhow::ensure!(
        views.report["workers"][0]["outcome"] == serde_json::json!("succeeded"),
        "and the one reviewer's own section agrees: {}\n{hint}",
        views.report["workers"][0]
    );

    // VIEW ONE: the exit status.
    anyhow::ensure!(
        views.exit_code == Some(1),
        "a run whose reviewer phase errored exits non-zero; it exited {:?}\n{hint}",
        views.exit_code
    );

    // VIEW TWO: the stored report, which `specs/Agent-Notification-Channel.md`
    // § "The final report" makes the one place a reader has to look.
    anyhow::ensure!(
        views.report["state"] == serde_json::json!("finished"),
        "the report must have reached a terminal state: {}\n{hint}",
        views.report["state"]
    );
    anyhow::ensure!(
        views.report["outcome"] == serde_json::json!("failed"),
        "and it must say the run FAILED, not succeeded — this assertion is the filed \
         defect: {}\n{hint}",
        views.report["outcome"]
    );
    // And it must say WHICH part, rather than failing for no stated reason over
    // a tally in which everything passed.
    let steps = views.report["runSteps"]
        .as_array()
        .with_context(|| format!("the report must carry its run steps\n{hint}"))?;
    let reviewer_step = steps
        .iter()
        .find(|step| step["id"] == serde_json::json!("reviewers"))
        .with_context(|| {
            format!(
                "the reviewer PHASE must be a step of its own when its failure is not in any \
                 verdict — without it the report says `failed` over `1 passed, 0 failed` and \
                 points the reader at the workers, which is exactly where the answer is \
                 not: {steps:?}\n{hint}"
            )
        })?;
    anyhow::ensure!(
        reviewer_step["outcome"] == serde_json::json!("failed"),
        "and that step must be the failed one: {reviewer_step}\n{hint}"
    );

    // VIEW THREE: the published event. Exactly one, for the whole run, and it
    // agrees with the other two.
    anyhow::ensure!(
        views.finished_events.len() == 1,
        "one unit of work publishes one `session.finished`; the queue holds {:?}\n{hint}",
        views.finished_events
    );
    let (summary, severity) = &views.finished_events[0];
    anyhow::ensure!(
        summary.contains(&format!("review {} failed", result.run_id)),
        "the published summary must say the run failed, so a supervising agent reading the \
         channel is told the same thing as one reading the report: {summary:?}\n{hint}"
    );
    anyhow::ensure!(
        !summary.contains("succeeded"),
        "and must not say it succeeded anywhere: {summary:?}\n{hint}"
    );
    anyhow::ensure!(
        summary.contains("reviewers failed"),
        "naming the phase, for the same reason the report does: {summary:?}\n{hint}"
    );
    anyhow::ensure!(
        severity == "warning",
        "a failed run is a warning on the channel, not info: {severity:?}\n{hint}"
    );

    // The run's resource disposition, which the filed issue asked for in the
    // same breath: "succeeded, and every resource released" and "succeeded, and
    // three workspaces are still held" are different outcomes for the reader.
    // This run released everything, and the report says so rather than leaving
    // the reader to query a row.
    anyhow::ensure!(
        views.report["disposition"] == serde_json::json!("released"),
        "the report states what became of the run's resources: {}\n{hint}",
        views.report["disposition"]
    );
    Ok(())
}

/// A run that nudged a reviewer four times reports four attempts and what is
/// left of the budget.
///
/// ## The measurement, from M7's goal
///
/// "A run that took 2h21m made four nudge attempts against
/// `REVIEWER_NUDGE_BUDGET`. Nothing reports the count, so a caller cannot tell a
/// slow reviewer from a reviewer being retried, and cannot tell how close the
/// run came to exhausting its budget."
///
/// Four attempts is the shape of a run that exhausted the budget: one read plus
/// `REVIEWER_NUDGE_BUDGET` retries. The run below reaches it the way the real
/// one did — by failing validation on every turn — through the real gate, the
/// real nudge composer and three real relaunches of the real launcher, so what
/// is counted is production's own arithmetic rather than the fixture's.
///
/// @tag review
/// @tag ah-cli
/// @tag e2e
#[test]
fn test_nudge_attempts_and_remaining_budget_are_reported() -> Result<()> {
    skip_in_ci_result!("drives the real ah review launcher and a real git binary");
    let result = review_harness::review_run::run_scripted_review(
        &review_harness::review_run::ScriptedReviewOptions {
            test_name: "m7-nudge-attempts-are-reported",
            run_dir_name: "m7nudges",
            reviewers: &[M7_REVIEWER],
            jobs: 1,
            agent_binary: &fake_claude_bin(),
            behavior: review_harness::behavior::MISSING_COMMIT,
            working_copy: "worktree",
            pin_report_path: false,
            keep_workspaces: false,
            fail_the_archive: false,
        },
    )?;
    let views = three_views(&result)?;
    let hint = &views.hint;

    // THE PREMISE: the run really did relaunch the reviewer three times. Read
    // off the nudge prompt files the production driver writes — one per
    // attempt, inside the reviewer's workspace — so "it was retried" is a
    // measurement and not an inference from the number this cell is about.
    let stdout = String::from_utf8_lossy(&result.output.stdout);
    for attempt in 1..=3 {
        anyhow::ensure!(
            stdout.contains(&format!(
                "{M7_REVIEWER} reviewer follow-up (attempt {attempt})"
            )),
            "the run must have relaunched the reviewer for attempt {attempt}; without that \
             there is nothing for the count to be about.\n{hint}"
        );
    }
    anyhow::ensure!(
        !stdout.contains("follow-up (attempt 4)"),
        "and must not exceed the budget: a fourth nudge would mean the count agrees with a \
         gate that is itself wrong.\n{hint}"
    );

    // THE CONCLUSION: the counts are in the stored report, per child.
    let attempts = views.report["attempts"].as_array().with_context(|| {
        format!(
            "the report must carry the retry accounting; a count that lives only in a log \
                 line leaves `ah session report` and `ah session show` nothing to agree \
                 on.\n{hint}"
        )
    })?;
    anyhow::ensure!(
        attempts.len() == 1,
        "one entry for the one child that was retried: {attempts:?}\n{hint}"
    );
    let entry = &attempts[0];
    anyhow::ensure!(
        entry["child"] == serde_json::json!(M7_REVIEWER),
        "naming WHICH child the attempts targeted: {entry}\n{hint}"
    );
    anyhow::ensure!(
        entry["attempts"] == serde_json::json!(4),
        "four attempts — one read plus three retries, which is the run the issue \
         measured: {entry}\n{hint}"
    );
    anyhow::ensure!(
        entry["nudgesSent"] == serde_json::json!(3),
        "three nudges delivered: {entry}\n{hint}"
    );
    anyhow::ensure!(
        entry["budget"] == serde_json::json!(3),
        "against a budget of three, carried with the count so a reader does not have to \
         know the constant: {entry}\n{hint}"
    );
    anyhow::ensure!(
        entry["remaining"] == serde_json::json!(0),
        "with nothing left of it, which is the fact that distinguishes a reviewer that was \
         retried to exhaustion from one that was slow: {entry}\n{hint}"
    );

    // And it reaches the caller through the command rather than only the file.
    let rendered = Command::new(review_harness::ah_binary_path())
        .args(["session", "report", &result.run_id])
        .env("AH_HOME", result.caller_home.path())
        .env("AH_DAEMON_DB_PATH", &result.ledger)
        .env_remove("AH_SESSION_ID")
        .reliable_output()
        .context("run ah session report")?;
    let printed = String::from_utf8_lossy(&rendered.stdout);
    anyhow::ensure!(
        rendered.status.success(),
        "`ah session report {}` must answer: {printed}{}\n{hint}",
        result.run_id,
        String::from_utf8_lossy(&rendered.stderr)
    );
    anyhow::ensure!(
        printed.contains("retries: 3 nudges across 1 reviewer")
            && printed.contains(&format!(
                "{M7_REVIEWER}: 4 attempts, 3 of 3 nudges sent, 0 left"
            )),
        "the advertised command prints the counts in its CONCISE default — a caller that \
         needs a flag to see them is the caller who cannot tell a slow reviewer from a \
         retried one: {printed}\n{hint}"
    );

    // And through `ah session show`, which is the other surface M7 names.
    let shown = Command::new(review_harness::ah_binary_path())
        .args(["session", "show", &result.run_id])
        .env("AH_HOME", result.caller_home.path())
        .env("AH_DAEMON_DB_PATH", &result.ledger)
        .env_remove("AH_SESSION_ID")
        .reliable_output()
        .context("run ah session show")?;
    let detail = String::from_utf8_lossy(&shown.stdout);
    anyhow::ensure!(
        shown.status.success(),
        "`ah session show {}` must answer: {detail}{}\n{hint}",
        result.run_id,
        String::from_utf8_lossy(&shown.stderr)
    );
    anyhow::ensure!(
        detail.contains(&format!(
            "Retries:   {M7_REVIEWER}: 4 attempts, 3 of 3 nudges sent, 0 left"
        )),
        "`show` reports the same counts from the same record: {detail}\n{hint}"
    );
    anyhow::ensure!(
        detail.contains("Resources: released"),
        "and the run's resource disposition beside them: {detail}\n{hint}"
    );
    Ok(())
}

/// A live run names the phase it is in, so "reviewers working" and
/// "reviewers done, resolving conflicts" are distinguishable from "finished"
/// without reading a log.
///
/// ## Why this is its own cell, and why it samples
///
/// The two cells above read what the run left behind, and the phase of a live
/// run is not in that: a run that has finished is in no phase, and the field is
/// absent from its report by construction. So the claim is about a state the
/// run passes *through*, and the only way to see one is to look while the run
/// is in it — the same situation, and the same device, as
/// `review_terminal_taxonomy.rs`'s work-ended cell.
///
/// It is a wide window rather than a race because of the run's shape. The
/// reviewer phase is announced before the first reviewer is launched and
/// resolved after the last nudged relaunch returns, and this run makes four
/// real launcher invocations — measured at 13.5 seconds of a 27-second run,
/// sampled every 25ms. Every distinct sample is retained, so a miss prints the
/// observed sequence instead of "false".
///
/// Announcing the reviewer phase up front is the part that was missing and is
/// worth stating: with the phase recorded only at the *boundaries after* it,
/// the longest phase of the run named nothing, and a reader polling during it
/// got `running` with no answer to "working or stuck" — which is the question
/// the deliverable exists for.
///
/// @tag review
/// @tag ah-cli
/// @tag e2e
#[test]
fn test_a_live_run_names_the_phase_it_is_in() -> Result<()> {
    skip_in_ci_result!("drives the real ah review launcher and a real git binary");
    let result = review_harness::review_run::run_scripted_review(
        &review_harness::review_run::ScriptedReviewOptions {
            test_name: "m7-a-live-run-names-its-phase",
            run_dir_name: "m7phase",
            reviewers: &[M7_REVIEWER],
            jobs: 1,
            agent_binary: &fake_claude_bin(),
            behavior: review_harness::behavior::MISSING_COMMIT,
            working_copy: "worktree",
            pin_report_path: false,
            keep_workspaces: false,
            fail_the_archive: false,
        },
    )?;
    let samples = &result.report_samples;
    let transcript = review_harness::review_run::report_transcript(samples);
    let hint = review_harness::review_run::log_hint(&result.log);

    // THE PREMISE: the sampler saw the run at all, and saw it live. A cell
    // whose sampler only ever caught the aftermath would make every claim
    // below vacuous.
    anyhow::ensure!(
        !samples.is_empty(),
        "the sampler never read a report for this run, so nothing below is about \
         anything.\n{transcript}{hint}"
    );
    let live: Vec<&review_harness::review_run::ReportSample> =
        samples.iter().filter(|sample| sample.state == "running").collect();
    anyhow::ensure!(
        !live.is_empty(),
        "no sample caught the run before it finished.\n{transcript}{hint}"
    );

    // THE CONCLUSION, part one: while the reviewers are working, the report
    // says so. This is the longest phase of the run and the one a reader is
    // most likely to be looking at.
    anyhow::ensure!(
        live.iter().any(|sample| sample.phase.as_deref() == Some("reviewers")),
        "a live run must name the phase it is in, and the reviewer phase — the longest one — \
         must be named from before the first reviewer is launched. Without it a reader \
         polling for thirteen seconds is told `running` and nothing else, which cannot \
         distinguish working from stuck.\n{transcript}{hint}"
    );

    // Part two: no sample may say the run finished while it was still in a
    // phase, and none may state an outcome while running. These are the two
    // readings the status inversion produced.
    for sample in samples {
        if sample.state == "running" {
            anyhow::ensure!(
                sample.outcome.is_none(),
                "at +{}ms a running run stated the outcome {:?}; `running` and a verdict in \
                 one document is the ambiguity this milestone removes.\n{transcript}{hint}",
                sample.at_millis,
                sample.outcome
            );
        } else {
            anyhow::ensure!(
                sample.phase.is_none(),
                "at +{}ms a finished run was still in phase {:?}; a run that has resolved \
                 every phase is in none of them.\n{transcript}{hint}",
                sample.at_millis,
                sample.phase
            );
        }
    }

    // Part three: the run really did pass from live to finished during the
    // sampling, so part two held over a transition rather than over one state.
    let last = samples.last().expect("non-empty, checked above");
    anyhow::ensure!(
        last.state == "finished" && last.outcome.is_some(),
        "the last sample must be the finished report, or part two was checked against a run \
         that never ended: {last:?}\n{transcript}{hint}"
    );
    Ok(())
}

/// The retry counts are reported on `ah review`'s **default** execution shape
/// too — an in-place single-reviewer run, which is a different gate call site.
///
/// ## Why the default shape needs a cell of its own
///
/// This is M6's earned rule applied: *if a flag changes which code path runs,
/// the default value of that flag needs a cell of its own.*
/// The review loop takes its prepared shape when
/// `jobs > 1 || working_copy != in-place`, so the cells above — which pass
/// `--working-copy worktree` — drive the prepared shape and never touch the
/// direct one (`runDirect` in `ah-lib/loops/review-fan-out.ts`), the shape a
/// caller who passes no flags reaches. Measured when the loop was Rust: with
/// the accounting removed from the direct shape only, every other M7 cell
/// stayed green.
///
/// The scripted outcome has to be different too, and that is the same fact from
/// the other side. The in-place path has no isolated workspace and no
/// `baseCommit`, so the fix-without-commit guard does not apply there and
/// `missing-commit` would pass the gate on its first read. `invalid-report` —
/// a report that is not JSON — is rejected by the schema validator itself,
/// which is the one gate every shape runs.
///
/// @tag review
/// @tag ah-cli
/// @tag e2e
#[test]
fn test_the_default_in_place_shape_reports_its_retries_too() -> Result<()> {
    skip_in_ci_result!("drives the real ah review launcher and a real git binary");
    let result = review_harness::review_run::run_scripted_review(
        &review_harness::review_run::ScriptedReviewOptions {
            test_name: "m7-in-place-retries-are-reported",
            run_dir_name: "m7inplace",
            reviewers: &[M7_REVIEWER],
            jobs: 1,
            agent_binary: &fake_claude_bin(),
            behavior: review_harness::behavior::INVALID_REPORT,
            // The default: `uses_prepared_workspaces` is false for this pair,
            // which is the whole point of the cell.
            working_copy: "in-place",
            pin_report_path: true,
            keep_workspaces: false,
            fail_the_archive: false,
        },
    )?;
    let views = three_views(&result)?;
    let hint = &views.hint;
    let stdout = String::from_utf8_lossy(&result.output.stdout);

    // THE PREMISE, part one: this really was the in-place path. The loop
    // names the tree each reviewer's session runs in, and only the in-place
    // shape names the caller's own checkout — an isolated reviewer's session
    // runs in a workspace the daemon provisioned.
    let in_place_line = format!(" in {}", result.repo.path().display());
    anyhow::ensure!(
        stdout.lines().any(|line| {
            line.trim_start().starts_with(&format!("{M7_REVIEWER}: session "))
                && line.trim_end().ends_with(&in_place_line)
        }),
        "this cell is about the shape that runs in the caller's checkout; the launcher ran \
         somewhere else, so it took the prepared path and the cell is not about the default \
         after all.\n{stdout}\n{hint}"
    );
    // Part two: the gate really did relaunch the reviewer, three times.
    for attempt in 1..=3 {
        anyhow::ensure!(
            stdout.contains(&format!(
                "{M7_REVIEWER} reviewer follow-up (attempt {attempt})"
            )),
            "the in-place run must have relaunched the reviewer for attempt {attempt}; \
             without that there is nothing for the count to be about.\n{hint}"
        );
    }

    // THE CONCLUSION: the counts reached the report this path writes, which is
    // a different writer — `finish_unreported_run`, the backstop for a run that
    // never reached a fan-out's own reporting step.
    let attempts = views.report["attempts"].as_array().with_context(|| {
        format!(
            "the in-place path's report must carry the retry accounting too; it is the shape \
             a caller gets with no flags at all.\n{hint}"
        )
    })?;
    anyhow::ensure!(
        attempts.len() == 1 && attempts[0]["child"] == serde_json::json!(M7_REVIEWER),
        "one entry, naming the child: {attempts:?}\n{hint}"
    );
    anyhow::ensure!(
        attempts[0]["attempts"] == serde_json::json!(4)
            && attempts[0]["nudgesSent"] == serde_json::json!(3)
            && attempts[0]["remaining"] == serde_json::json!(0),
        "four attempts, three nudges, nothing left of the budget: {}\n{hint}",
        attempts[0]
    );
    Ok(())
}

/// A run that did not give its resources back says so in the report, and the
/// report does not read as an unqualified success.
///
/// ## The filed issue's second half, quoted
///
/// `issues/2026-09-30-a-run-reports-success-while-erroring-and-leaving-its-session-unfinished.org`
/// § "Expected": `specs/Task-Resource-Management.md` § "Summary" promises
/// "anything unresolved is **surfaced to a human**", and a run whose resources
/// were not released is exactly such a fact — "it is the difference between
/// 'done' and 'done, and something of yours is still allocated'". The report
/// said neither; the only record was a `sessions` row an operator would have
/// had to know to query. The issue also says what the answer must not be:
/// "'Succeeded with resources held' should probably not read as a failure — the
/// review did succeed — but it must not read as an unqualified success either."
///
/// `--keep-workspaces` is the reachable way to produce a non-default
/// disposition: the teardown promotes each reviewer's workspace to a persistent
/// resource intent rather than releasing it. A workspace that *refused* to
/// release (`held`) needs a provider that fails on demand, which no fixture
/// here has — so that third answer is pinned at the unit layer only, where
/// `test_the_run_outcome_is_derived_from_every_phase_not_the_reviewer_phase`
/// drives all three.
///
/// @tag review
/// @tag ah-cli
/// @tag e2e
#[test]
fn test_the_report_states_the_runs_resource_disposition() -> Result<()> {
    skip_in_ci_result!("drives the real ah review launcher and a real git binary");
    let result = review_harness::review_run::run_scripted_review(
        &review_harness::review_run::ScriptedReviewOptions {
            test_name: "m7-the-report-states-the-resource-disposition",
            run_dir_name: "m7kept",
            reviewers: &[M7_REVIEWER],
            jobs: 1,
            agent_binary: &fake_claude_bin(),
            // A reviewer that commits and reports honestly, so the review
            // itself succeeds and the disposition is the only thing left to
            // say.
            behavior: review_harness::behavior::SUCCESS,
            working_copy: "worktree",
            pin_report_path: false,
            keep_workspaces: true,
            fail_the_archive: false,
        },
    )?;
    let views = three_views(&result)?;
    let hint = &views.hint;

    // THE PREMISE: the review succeeded. Without this the cell would be about
    // a failing run, where the disposition is not what a reader is told.
    anyhow::ensure!(
        views.exit_code == Some(0),
        "the premise of this cell is a run that SUCCEEDED while keeping its workspaces; it \
         exited {:?}\n{hint}",
        views.exit_code
    );
    anyhow::ensure!(
        views.report["outcome"] == serde_json::json!("succeeded"),
        "and reports success — keeping a workspace on purpose is not a failure: {}\n{hint}",
        views.report["outcome"]
    );

    // THE CONCLUSION, part one: the report names the disposition, and it is not
    // `released`.
    anyhow::ensure!(
        views.report["disposition"] == serde_json::json!("kept"),
        "a run asked to keep its workspaces states that, rather than claiming it let them \
         go: {}\n{hint}",
        views.report["disposition"]
    );

    // Part two: through the advertised command, where it changes both lines.
    let rendered = Command::new(review_harness::ah_binary_path())
        .args(["session", "report", &result.run_id])
        .env("AH_HOME", result.caller_home.path())
        .env("AH_DAEMON_DB_PATH", &result.ledger)
        .env_remove("AH_SESSION_ID")
        .reliable_output()
        .context("run ah session report")?;
    let printed = String::from_utf8_lossy(&rendered.stdout);
    anyhow::ensure!(
        rendered.status.success(),
        "`ah session report {}` must answer: {printed}{}\n{hint}",
        result.run_id,
        String::from_utf8_lossy(&rendered.stderr)
    );
    anyhow::ensure!(
        printed.contains("succeeded") && printed.contains("resources kept"),
        "the verdict line says both — the review succeeded AND something of the caller's is \
         still allocated: {printed}\n{hint}"
    );
    anyhow::ensure!(
        !printed.contains("next: nothing"),
        "and the next action must not be `nothing`: that is the exact line the filed issue \
         quotes as the defect, printed over a run that had left a resource \
         behind.\n{printed}\n{hint}"
    );
    anyhow::ensure!(
        printed.contains("--artifacts"),
        "it points at the coordinates that name what to clean up: {printed}\n{hint}"
    );
    Ok(())
}

/// A phase that fails **after** the reviewers reaches the exit status, the
/// stored report and the published event alike.
///
/// ## Why a second erroring cell, and why the archive
///
/// `test_a_run_that_errors_does_not_report_success` fails the *reviewer* phase,
/// which is the phase the filed defect's run failed. This one fails a phase
/// that resolves after the point where the run used to publish its
/// `session.finished` and write its finished report — and that ordering is what
/// the first cell cannot see, because a reviewer-phase failure is known before
/// either write whichever order they are in. Measured: with the publish moved
/// back ahead of the teardown, every other M7 cell stayed green.
///
/// The archive is the one post-reviewer phase a fixture can fail on demand
/// (a read-only `<run dir>/reports`), and `specs/Agent-Notification-Channel.md`
/// § "The final report" is explicit that a run's terminal state is derived from
/// "the steps the run owns" — the issue's own § "Where the specification is
/// incomplete" notes that teardown was missing from that list, which is what
/// this and the disposition cell close between them.
///
/// @tag review
/// @tag ah-cli
/// @tag e2e
#[test]
fn test_a_phase_that_fails_after_the_reviewers_reaches_every_surface() -> Result<()> {
    skip_in_ci_result!("drives the real ah review launcher and a real git binary");
    let result = review_harness::review_run::run_scripted_review(
        &review_harness::review_run::ScriptedReviewOptions {
            test_name: "m7-a-late-phase-failure-reaches-every-surface",
            run_dir_name: "m7late",
            reviewers: &[M7_REVIEWER],
            jobs: 1,
            agent_binary: &fake_claude_bin(),
            // A reviewer that does everything right, so the ONLY thing wrong
            // with this run is a phase that happens after it.
            behavior: review_harness::behavior::SUCCESS,
            working_copy: "worktree",
            pin_report_path: false,
            keep_workspaces: false,
            fail_the_archive: true,
        },
    )?;
    let views = three_views(&result)?;
    let hint = &views.hint;

    // THE PREMISE: the reviewer passed, and the reviewer phase did not fail.
    // Without this the cell would be a duplicate of the one above.
    let tally = &views.report["tally"];
    anyhow::ensure!(
        tally["succeeded"] == serde_json::json!(1) && tally["failed"] == serde_json::json!(0),
        "the premise is a run whose reviewers all passed: {tally}\n{hint}"
    );
    let steps = views.report["runSteps"]
        .as_array()
        .with_context(|| format!("the report must carry its run steps\n{hint}"))?;
    anyhow::ensure!(
        !steps.iter().any(|step| step["id"] == serde_json::json!("reviewers")),
        "and whose reviewer PHASE did not fail either — a reviewers step here would mean \
         this cell is about the same failure as the one above: {steps:?}\n{hint}"
    );
    let archive = steps
        .iter()
        .find(|step| step["id"] == serde_json::json!("archive"))
        .with_context(|| format!("the archive must be a phase of the run: {steps:?}\n{hint}"))?;
    anyhow::ensure!(
        archive["outcome"] == serde_json::json!("failed"),
        "the premise's other half: the archive really did fail — if it did not, the fixture \
         did not seal the directory and every assertion below is vacuous: \
         {archive}\n{hint}"
    );

    // THE CONCLUSION: all three views agree, and they could only have been
    // written after the phase that decided them.
    anyhow::ensure!(
        views.exit_code == Some(1),
        "the run exits non-zero: {:?}\n{hint}",
        views.exit_code
    );
    anyhow::ensure!(
        views.report["outcome"] == serde_json::json!("failed"),
        "the report says it failed: {}\n{hint}",
        views.report["outcome"]
    );
    anyhow::ensure!(
        views.finished_events.len() == 1,
        "one event for the run: {:?}\n{hint}",
        views.finished_events
    );
    let (summary, _) = &views.finished_events[0];
    anyhow::ensure!(
        summary.contains(&format!("review {} failed", result.run_id))
            && summary.contains("archive failed"),
        "and the published event says it failed, naming the phase — which it cannot do if it \
         was sent before that phase ran: {summary:?}\n{hint}"
    );
    anyhow::ensure!(
        !summary.contains("succeeded"),
        "and never says succeeded: {summary:?}\n{hint}"
    );
    Ok(())
}
