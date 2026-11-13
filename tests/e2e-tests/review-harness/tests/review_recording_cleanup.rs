// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Higher-layer regression coverage for review credential hygiene: what a
//! review run, whose reviewers its daemon launches, leaves behind. This drives
//! the real `ah review` command against the REAL `claude` binary, with only the
//! upstream LLM provider mocked.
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

use ah_process_output::ReliableOutput;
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
    let output = Command::new("git").arg("-C").arg(cwd).args(args).reliable_output()?;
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
/// carry no base commit (`ah-lib/loops/review-fan-out.ts`, the in-place
/// shape), and both gates return `Ok(())`
/// whenever there is no base commit, whatever `fixes_applied` contains
/// (`ah-lib/loops/review-gates.ts`). Arming them requires a base commit,
/// supplied only by an isolated reviewer workspace — a different invocation with a different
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

/// Where the run's reviewers were launched from: the run's own daemon
/// namespace. `ah review` runs as a workflow task on that daemon, and the
/// daemon launches every reviewer with the run's launch envelope
/// (`--home-isolation isolated --account …`), so the managed agent home, the
/// recordings and the session ledger are the daemon's.
///
/// (Until the review became an orchestration-SDK consumer, `ah review` ran a
/// private recording daemon of its own under
/// `<run dir>/recording-daemon/review-recording-daemon`; the run's own daemon
/// namespace is that daemon now, and these assertions moved with it.)
fn daemon_home(result: &ReviewCommandResult) -> &Path {
    result.daemon.daemon().home()
}

/// The credential stays where every isolated launch keeps it, and nowhere a
/// review leaves behind.
///
/// Until the review became an orchestration-SDK consumer, `ah review` gave its
/// reviewers a PRIVATE agent home inside the run directory — a postmortem
/// artifact the run keeps — so it had to retire the projected credential from
/// it on shutdown, and this asserted that it did. The reviewer is now a session
/// the run's daemon launches with the envelope's `--home-isolation isolated
/// --account …`, exactly like `ah claude --account …`: the projection lives in
/// the daemon namespace's managed agent home (`<AH_HOME>/agents/claude`), the
/// launcher's own store, and the run directory holds no agent home at all. So
/// the assertions are, in order:
///
/// - the projection HAPPENED, in the managed home — without it every absence
///   below would be vacuous, the trap `apply_mock_provider_env` documents;
/// - no agent home was put under the run directory;
/// - no retained review artifact — anything under the run directory, and the
///   run's log — carries the secret.
fn assert_secret_material_absent(result: &ReviewCommandResult) -> Result<()> {
    let agent_home = daemon_home(result).join("agents/claude");
    let credential_file = agent_home.join(".claude/.credentials.json");
    let projection_marker = agent_home.join(".agent-harbor/credential-projection.json");
    anyhow::ensure!(
        credential_file.is_file() && projection_marker.is_file(),
        "the launcher did not project the stored account into the managed agent home at {}, \
         so the absences asserted below would be about a secret that was never in play; {}",
        agent_home.display(),
        log_hint(&result.log)
    );
    anyhow::ensure!(
        !result.run_dir.join("recording-daemon").exists(),
        "the run directory holds a private daemon or agent home again at {}; {}",
        result.run_dir.join("recording-daemon").display(),
        log_hint(&result.log)
    );
    let mut stray_homes = Vec::new();
    collect_files(&result.run_dir, &mut stray_homes).with_context(|| log_hint(&result.log))?;
    stray_homes.retain(|path| {
        path.ends_with(".claude/.credentials.json")
            || path.ends_with(".claude/agent-harbor-auth-token")
            || path.ends_with(".agent-harbor/credential-projection.json")
    });
    anyhow::ensure!(
        stray_homes.is_empty(),
        "credential files were written under the run directory: {stray_homes:?}; {}",
        log_hint(&result.log)
    );

    let mut artifact_files = Vec::new();
    collect_files(&result.run_dir, &mut artifact_files).with_context(|| log_hint(&result.log))?;
    artifact_files.push(result.log.clone());
    // The reviewed repository is retained too — it is the caller's — and an
    // in-place reviewer works directly in it: its working tree and the
    // uncompressed parts of its git directory (refs, logs, config, index) are
    // byte-scanned like the run directory. Git OBJECTS are zlib-compressed, so a
    // byte scan of them would prove nothing; what they hold is checked below
    // through git itself.
    let mut repository_files = Vec::new();
    collect_files(result.repo.path(), &mut repository_files)
        .with_context(|| log_hint(&result.log))?;
    let objects = result.repo.path().join(".git").join("objects");
    artifact_files.extend(repository_files.into_iter().filter(|path| !path.starts_with(&objects)));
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
    // Everything git holds for the repository, decompressed: every reachable
    // and dangling object's content, as `git` itself reads it — so a secret a
    // reviewer committed (or that leaked into a commit message) is found even
    // though the object files themselves are compressed.
    let history = git_stdout(result.repo.path(), &["log", "--all", "--reflog", "-p"])
        .with_context(|| log_hint(&result.log))?;
    let unreachable = git_stdout(
        result.repo.path(),
        &["fsck", "--unreachable", "--no-progress"],
    )
    .with_context(|| log_hint(&result.log))?;
    let mut object_texts = vec![history];
    for line in unreachable.lines() {
        if let Some(id) = line.split_whitespace().nth(2) {
            object_texts.push(
                git_stdout(result.repo.path(), &["cat-file", "-p", id])
                    .with_context(|| log_hint(&result.log))?,
            );
        }
    }
    for text in &object_texts {
        for secret in [SECRET, REFRESH_SECRET] {
            anyhow::ensure!(
                !text.contains(secret),
                "secret material reached the reviewed repository's git objects; {}",
                log_hint(&result.log)
            );
        }
    }
    Ok(())
}

fn assert_postmortem_artifacts_remain(result: &ReviewCommandResult) -> Result<()> {
    let daemon_home = daemon_home(result);
    anyhow::ensure!(
        daemon_home.join("daemon.sqlite").is_file(),
        "the daemon database must remain inspectable; {}",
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

/// The real review command leaves no credential in anything it retains — its
/// run directory, its log — while the report, the daemon database and the AHR
/// recording stay inspectable.
///
/// @tag review
/// @tag security
/// @tag e2e
#[test]
fn review_artifacts_carry_no_credentials_but_keep_recordings() -> Result<()> {
    require_host!();
    let result = run_review_command(&ReviewRunOptions {
        scenario: "review-recording-cleanup-success.yaml",
        test_name: "review-recording-credential-cleanup-success",
        run_dir_name: "security-vm-exec",
        reviewers: &[REVIEWER],
        jobs: 1,
        enclosing_session: None,
        working_copy: "in-place",
        project_loop: None,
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
/// preserve the failure while still keeping credentials out of everything it
/// retains, and keeping the daemon's diagnostic state.
///
/// @tag review
/// @tag security
/// @tag e2e
#[test]
fn review_failure_artifacts_carry_no_credentials_and_keep_postmortem_state() -> Result<()> {
    require_host!();
    let result = run_review_command(&ReviewRunOptions {
        scenario: "review-recording-cleanup-reviewer-failure.yaml",
        test_name: "review-recording-credential-cleanup-reviewer-failure",
        run_dir_name: "security-vm-exec",
        reviewers: &[REVIEWER],
        jobs: 1,
        enclosing_session: None,
        working_copy: "in-place",
        project_loop: None,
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
