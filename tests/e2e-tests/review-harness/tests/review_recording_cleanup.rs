// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Higher-layer regression coverage for private review recording-daemon
//! credential cleanup. This drives the real `ah review` command against the
//! REAL `claude` binary, with only the upstream LLM provider mocked.
//!
//! # The seam
//!
//! Per `milestones/ah-workflow-commands.milestones.org`: "no test may reach a
//! real cloud LLM service. The only thing a test mocks is the **LLM API
//! provider** ... Everything below that seam is the real thing: the real agent
//! binary, the real argv contract, the real session files, the real launcher."
//!
//! This file used to script the AGENT instead — a `fake-claude-reviewer` copied
//! onto `PATH` under the name `claude`. That sits ABOVE the seam, so the argv
//! contract, the credential projection Claude Code actually consumes, and the
//! session files it writes all went untested. Worse, the substitution did not
//! even hold: `ah` resolves a session's agent through
//! `ah_agents::binary_resolver::resolve_preferred_binary`, which consults the
//! per-agent override variable and the user's own `~/.local/bin` BEFORE `PATH`
//! — by design, so that nothing merely able to prepend to `PATH` can choose
//! which binary runs with the user's credentials. On a machine with a real
//! `~/.local/bin/claude`, this suite therefore ran the developer's real,
//! credentialed Claude Code against a live provider while every one of its own
//! assertions passed.
//!
//! The stub itself is NOT deleted: `review_gate_cells.rs` still drives it
//! directly, without a launcher, to exercise the review gates against scripted
//! file-system effects. That use never reaches a provider.

use std::fs;
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result};
use review_harness::review_run::{
    REFRESH_SECRET, ReviewCommandResult, ReviewRunOptions, SECRET, assert_llm_traffic_was_mocked,
    collect_files, log_hint, run_review_command,
};

/// The single reviewer these runs fan out to.
const REVIEWER: &str = "security";

/// Skip — loudly, through `ci-skip-tracker` — when this host cannot run the
/// case, and NEVER substitute a stand-in.
///
/// `unavailable_for` covers all three prerequisites at once: the `ah` binary,
/// the `llm-api-proxy` binary, and the agent CLI itself. Substituting a scripted
/// agent for a missing `claude` is exactly the anti-pattern this file was
/// converted away from, so absence must skip rather than degrade.
macro_rules! require_host {
    () => {
        if let Some(unavailable) = loop_modes_e2e::unavailable_for(
            review_harness::review_run::AGENT,
            loop_modes_e2e::Seam::SessionEdit,
        ) {
            ci_skip_tracker::record_skipped_test(
                concat!(module_path!(), "::", line!()),
                &unavailable.reason(),
            );
            return Ok(());
        }
    };
}

/// Read a git command's stdout from `cwd`.
fn git_stdout(cwd: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git").arg("-C").arg(cwd).args(args).output()?;
    anyhow::ensure!(
        output.status.success(),
        "git {args:?} in {} failed: {}",
        cwd.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// The reviewer's fix must exist as a REAL git commit made by the real agent.
///
/// This is the coverage the single-Write version of this scenario did not have.
/// It proves three things a report file alone cannot: that Claude Code's Bash
/// tool ran, that it drove real git in the review workspace, and that the
/// multi-round conversation reached its later rounds in order (the commit
/// contains the file from an earlier round).
///
/// # This is NOT guard coverage
///
/// It does not exercise the fix-without-commit or hallucination guards. Both are
/// unreachable on this command's path: an in-place single-reviewer run's plans
/// carry `base_commit: None` (`build_direct_plans` in
/// `crates/ah-cli/src/review/step.rs`), and both guards return `Ok(())`
/// whenever `base_commit` is `None`, whatever `fixes_applied` contains
/// (`validate_workspace_has_commit_for_fixes`,
/// `validate_workspace_changed_paths_for_fixes`). Arming them requires
/// `base_commit: Some(..)`, supplied only by the prepared-workspaces path
/// (`build_prepared_plans`) — a different invocation with a different
/// `run_dir` layout than every credential assertion here is written against.
/// Guard coverage lives in `review_gate_cells.rs`. Read the assertions below as
/// evidence about the AGENT, not about the gates.
fn assert_reviewer_committed_its_fix(
    result: &ReviewCommandResult,
    report: &serde_json::Value,
) -> Result<()> {
    let fixed_path = "src/input_validation.rs";

    let fixes =
        report
            .get("fixes_applied")
            .and_then(serde_json::Value::as_array)
            .with_context(|| {
                format!(
                    "report must carry a fixes_applied array; {}",
                    log_hint(&result.log)
                )
            })?;
    anyhow::ensure!(
        fixes
            .iter()
            .any(|fix| { fix.get("path").and_then(serde_json::Value::as_str) == Some(fixed_path) }),
        "the report must claim the fix the reviewer actually made at {fixed_path}; \
         report={report}; {}",
        log_hint(&result.log)
    );

    // The file is on disk in the review workspace...
    let workspace = result.repo.path();
    anyhow::ensure!(
        workspace.join(fixed_path).is_file(),
        "the reviewer's fix must exist in the workspace at {fixed_path}; {}",
        log_hint(&result.log)
    );

    // ...and it is COMMITTED, not merely written. `--name-only` against the tip
    // commit is the direct question: did the agent's own `git commit` capture
    // this path?
    let subjects = git_stdout(workspace, &["log", "--format=%s"])?;
    anyhow::ensure!(
        subjects.lines().count() >= 2,
        "the reviewer must have added a commit beyond the fixture's `seed`; \
         history={subjects:?}; {}",
        log_hint(&result.log)
    );
    let tip_paths = git_stdout(workspace, &["show", "--name-only", "--format=", "HEAD"])?;
    anyhow::ensure!(
        tip_paths.lines().any(|line| line.trim() == fixed_path),
        "the tip commit must contain {fixed_path}, proving the agent's Bash tool \
         drove real git rather than only writing files; tip touched {tip_paths:?}; {}",
        log_hint(&result.log)
    );
    Ok(())
}

fn assert_secret_material_absent(result: &ReviewCommandResult) -> Result<()> {
    let daemon_home = result.run_dir.join("recording-daemon/review-recording-daemon");
    let agent_home = daemon_home.join("agents/claude");
    let credential_file = agent_home.join(".claude/.credentials.json");
    let helper_token_file = agent_home.join(".claude/agent-harbor-auth-token");
    let projection_marker = agent_home.join(".agent-harbor/credential-projection.json");
    anyhow::ensure!(
        !credential_file.exists(),
        "projected Claude credential survived review shutdown at {}; {}",
        credential_file.display(),
        log_hint(&result.log)
    );
    anyhow::ensure!(
        !helper_token_file.exists(),
        "derived Claude auth-helper token survived review shutdown at {}; {}",
        helper_token_file.display(),
        log_hint(&result.log)
    );
    anyhow::ensure!(
        !projection_marker.exists(),
        "credential projection marker survived review shutdown at {}; {}",
        projection_marker.display(),
        log_hint(&result.log)
    );

    let mut artifact_files = Vec::new();
    collect_files(&result.run_dir, &mut artifact_files).with_context(|| log_hint(&result.log))?;
    artifact_files.push(result.log.clone());
    for path in artifact_files {
        let bytes = fs::read(&path).with_context(|| {
            format!(
                "read retained review artifact {}; {}",
                path.display(),
                log_hint(&result.log)
            )
        })?;
        for secret in [SECRET.as_bytes(), REFRESH_SECRET.as_bytes()] {
            anyhow::ensure!(
                !bytes.windows(secret.len()).any(|window| window == secret),
                "secret material remained in retained artifact {}; {}",
                path.display(),
                log_hint(&result.log)
            );
        }
    }
    Ok(())
}

fn assert_postmortem_artifacts_remain(result: &ReviewCommandResult) -> Result<()> {
    let daemon_home = result.run_dir.join("recording-daemon/review-recording-daemon");
    anyhow::ensure!(
        daemon_home.join("daemon.sqlite").is_file(),
        "private daemon database must remain inspectable; {}",
        log_hint(&result.log)
    );
    anyhow::ensure!(
        daemon_home.join("agents/claude").is_dir(),
        "non-secret agent HOME state must remain inspectable; {}",
        log_hint(&result.log)
    );

    let recordings_dir = daemon_home.join("recordings");
    let mut recording_files = Vec::new();
    collect_files(&recordings_dir, &mut recording_files).with_context(|| log_hint(&result.log))?;
    anyhow::ensure!(
        recording_files.iter().any(|path| {
            path.extension().is_some_and(|extension| extension == "ahr")
                && fs::metadata(path).is_ok_and(|metadata| metadata.len() > 0)
        }),
        "at least one non-empty AHR recording must remain after shutdown; files={recording_files:?}; {}",
        log_hint(&result.log)
    );
    Ok(())
}

/// The real review command must retire the credential capability when its
/// private recording daemon stops, without deleting the resulting report,
/// daemon database, or AHR recording.
///
/// @tag review
/// @tag security
/// @tag e2e
#[test]
fn review_shutdown_removes_projected_credentials_but_keeps_recording_artifacts() -> Result<()> {
    require_host!();
    let result = run_review_command(&ReviewRunOptions {
        scenario: "review-recording-cleanup-success.yaml",
        test_name: "review-recording-credential-cleanup-success",
        run_dir_name: "security-vm-exec",
        reviewers: &[REVIEWER],
        jobs: 1,
        enclosing_session: None,
        working_copy: "in-place",
        run_dir: None,
    })?;
    assert_llm_traffic_was_mocked(&result)?;
    anyhow::ensure!(
        result.output.status.success(),
        "ah review failed with {}; {}",
        result.output.status,
        log_hint(&result.log)
    );

    let report_bytes = fs::read(&result.report_file).with_context(|| {
        format!(
            "review report must remain inspectable at {}; {}",
            result.report_file.display(),
            log_hint(&result.log)
        )
    })?;
    let report: serde_json::Value = serde_json::from_slice(&report_bytes).with_context(|| {
        format!(
            "review report must be valid structured JSON; {}",
            log_hint(&result.log)
        )
    })?;
    anyhow::ensure!(
        report.get("verdict") == Some(&serde_json::Value::String("pass".to_string())),
        "review report must contain an exact pass verdict; report={report}; {}",
        log_hint(&result.log)
    );
    anyhow::ensure!(
        report.get("fixes_applied").is_some_and(serde_json::Value::is_array)
            && report.get("blocking_issues").is_some_and(serde_json::Value::is_array)
            && report.get("warnings").is_some_and(serde_json::Value::is_array),
        "review report arrays must retain their schema shape; report={report}; {}",
        log_hint(&result.log)
    );

    assert_reviewer_committed_its_fix(&result, &report)?;
    assert_secret_material_absent(&result)?;
    assert_postmortem_artifacts_remain(&result)?;

    Ok(())
}

/// Reviewer failure is a separately owned terminal path: the command must
/// preserve the failure while still retiring projected credentials and keeping
/// the daemon's diagnostic state.
///
/// @tag review
/// @tag security
/// @tag e2e
#[test]
fn review_failure_still_removes_projected_credentials_and_keeps_postmortem_state() -> Result<()> {
    require_host!();
    let result = run_review_command(&ReviewRunOptions {
        scenario: "review-recording-cleanup-reviewer-failure.yaml",
        test_name: "review-recording-credential-cleanup-reviewer-failure",
        run_dir_name: "security-vm-exec",
        reviewers: &[REVIEWER],
        jobs: 1,
        enclosing_session: None,
        working_copy: "in-place",
        run_dir: None,
    })?;
    assert_llm_traffic_was_mocked(&result)?;
    anyhow::ensure!(
        !result.output.status.success(),
        "scripted reviewer failure unexpectedly succeeded; {}",
        log_hint(&result.log)
    );
    anyhow::ensure!(
        !result.report_file.exists(),
        "failing reviewer unexpectedly produced a report at {}; {}",
        result.report_file.display(),
        log_hint(&result.log)
    );

    assert_secret_material_absent(&result)?;
    assert_postmortem_artifacts_remain(&result)?;

    Ok(())
}
