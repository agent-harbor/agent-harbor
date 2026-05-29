// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Higher-layer end-to-end cells for the review system.
//!
//! These tests exercise the entire reviewer-commit and hallucination
//! pipeline on the wire format the production reviewer produces — a JSON
//! report sitting next to a real git history — without spinning up the
//! `ah review` campaign coordinator. The campaign coordinator's per-
//! reviewer launch path is already pinned by the Layer-1 unit tests added
//! in commits `15343ed86`, `de1606e53`, and `93827d961`; this crate's job
//! is to prove that an end-to-end "claude wrote a report and committed"
//! hand-off passes the same validators when staged via the documented
//! schema.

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
    let out = Command::new("git").arg("-C").arg(cwd).args(args).output()?;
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
/// what `validate_workspace_changed_paths_for_fixes` would do.
fn diff_names(cwd: &Path, base: &str) -> Result<Vec<String>> {
    let out = Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(["diff", "--name-only", &format!("{base}..HEAD")])
        .output()?;
    anyhow::ensure!(out.status.success(), "git diff failed");
    Ok(String::from_utf8(out.stdout)?.lines().map(|s| s.to_string()).collect())
}

/// Return the current `HEAD` short SHA.
fn head_sha(cwd: &Path) -> Result<String> {
    let out = Command::new("git").arg("-C").arg(cwd).args(["rev-parse", "HEAD"]).output()?;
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
/// `validate_workspace_has_commit_for_fixes` checks `git log <base>..HEAD`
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
/// the schema-conformance check `read_review_report` performs in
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
