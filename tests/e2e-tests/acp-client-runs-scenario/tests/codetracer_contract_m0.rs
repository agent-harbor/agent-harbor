// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! CodeTracer M0 Agent Harbor REST integration proof.
//!
//! Spec references:
//! - `docs/contributors/Designing-Automated-Tests.md`
//! - `tests/unified-e2e/Unified-E2E-Test-Design.md`
//! - `tests/unified-e2e/Complete-REST-Scenario-Contract.md`
//! - `specs/Public/Scenario-Format.md`
//! - `specs/Public/REST-Service/API.md`
//! - `specs/Public/Session-Events.md`
//! - `specs/Public/Workspaces.md`
//! - `specs/Public/Composable-Branch-Agent-Workflow.md`
//!
//! This extends the existing REST E2E harness instead of adding a CodeTracer-only
//! harness. The scenario runs a real REST server, real ACP mock-agent process,
//! real git worktree provisioning, real filesystem edits/terminal command
//! execution, and real event history/SSE collection. The only scripted boundary
//! is the mock-agent scenario; no Agent Harbor recording append/finalize API is
//! part of this CodeTracer contract.

use acp_client_runs_scenario::{
    RestTaskHarnessBuilder,
    test_harness::{TestEvent, TestHarness, TestState},
};
use ah_rest_api_contract::{ListSessionFilesQuery, SessionFileDiffQuery};
use anyhow::{Context, Result, bail};
use ci_skip_tracker::skip_if_binary_unavailable;
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};
use tempfile::TempDir;
use tracing::info;

fn init_tracing() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_test_writer()
        .try_init();
}

fn scenarios_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("tests")
        .join("scenarios")
}

fn run_git(repo: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(repo)
        .output()
        .with_context(|| format!("run git {}", args.join(" ")))?;
    if !output.status.success() {
        bail!(
            "git {} failed: stdout={} stderr={}",
            args.join(" "),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn seed_git_repo(repo: &Path) -> Result<String> {
    fs::create_dir_all(repo.join("src"))?;
    fs::write(repo.join("src/app.txt"), "base line\n")?;
    fs::write(repo.join("README.md"), "# CodeTracer M0 fixture\n")?;
    fs::write(
        repo.join("ct-agent-session"),
        "#!/usr/bin/env sh\nprintf 'ct command recorded %s\\n' \"$3\"\nprintf 'ct command recorded %s\\n' \"$3\" > ct-command.log\n",
    )?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let mut perms = fs::metadata(repo.join("ct-agent-session"))?.permissions();
        perms.set_mode(0o755);
        fs::set_permissions(repo.join("ct-agent-session"), perms)?;
    }

    run_git(repo, &["init", "-b", "main"])?;
    run_git(repo, &["config", "user.email", "test@test.local"])?;
    run_git(repo, &["config", "user.name", "Test User"])?;
    run_git(repo, &["config", "commit.gpgsign", "false"])?;
    run_git(repo, &["add", "."])?;
    run_git(repo, &["commit", "-m", "Initial CodeTracer M0 fixture"])?;
    run_git(repo, &["rev-parse", "HEAD"])
}

fn assert_completed(events: &[TestEvent]) {
    assert!(
        events.iter().any(|event| matches!(
            event,
            TestEvent::Status {
                state: TestState::Completed,
                ..
            }
        )),
        "REST task should emit a completed status; events={events:#?}"
    );
}

fn assert_tool_execution(events: &[TestEvent]) {
    let tool_events: Vec<_> = events
        .iter()
        .filter(|event| {
            matches!(
                event,
                TestEvent::ToolUse { .. } | TestEvent::ToolResult { .. }
            )
        })
        .collect();
    let ct_execution_id = events.iter().find_map(|event| match event {
        TestEvent::ToolUse {
            name,
            args,
            execution_id,
            ..
        } if name == "runCmd"
            && args
                .to_string()
                .contains("./ct-agent-session record --session codetracer-contract-m0") =>
        {
            Some(execution_id.as_str())
        }
        _ => None,
    });
    let tool_result_seen = ct_execution_id.is_some_and(|ct_execution_id| {
        events.iter().any(|event| {
            matches!(
                event,
                TestEvent::ToolResult { output, execution_id, .. }
                    if execution_id == ct_execution_id
                        && output.contains("ct command recorded codetracer-contract-m0")
            )
        })
    });

    assert!(
        ct_execution_id.is_some(),
        "ct command ToolUse must be surfaced in SSE-collected events; tool_events={tool_events:#?}"
    );
    assert!(
        tool_result_seen,
        "ct command ToolResult must be surfaced in SSE-collected events; tool_events={tool_events:#?}"
    );
}

fn history_contains_ct_command(history: &Value) -> bool {
    let text = decoded_history_text(history).join("\n");
    text.contains("./ct-agent-session record --session codetracer-contract-m0")
        && text.contains("ct command recorded codetracer-contract-m0")
}

fn decoded_history_text(value: &Value) -> Vec<String> {
    let mut out = Vec::new();
    collect_decoded_history_text(value, &mut out);
    out
}

fn collect_decoded_history_text(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::String(text) => out.push(text.clone()),
        Value::Array(items) => {
            if let Some(text) = decode_json_byte_array(items) {
                out.push(text);
            }
            for item in items {
                collect_decoded_history_text(item, out);
            }
        }
        Value::Object(map) => {
            for value in map.values() {
                collect_decoded_history_text(value, out);
            }
        }
        _ => {}
    }
}

fn decode_json_byte_array(items: &[Value]) -> Option<String> {
    let bytes: Option<Vec<u8>> = items
        .iter()
        .map(|item| item.as_u64().and_then(|byte| u8::try_from(byte).ok()))
        .collect();
    bytes.and_then(|bytes| String::from_utf8(bytes).ok())
}

/// Verifies the CodeTracer-required Agent Harbor REST behavior at the existing
/// REST E2E integration layer.
///
/// @tag codetracer
/// @tag e2e
/// @tag integration
/// @tag rest
/// @tag git_worktree
/// @spec specs/Public/REST-Service/API.md
/// @spec specs/Public/Session-Events.md
/// @spec specs/Public/Workspaces.md
/// @spec specs/Public/Scenario-Format.md
#[tokio::test]
async fn e2e_codetracer_contract_worktree_changed_files_diff_and_ct_command() -> Result<()> {
    init_tracing();
    skip_if_binary_unavailable!("mock-agent", "CodeTracer M0 REST E2E requires mock-agent");
    skip_if_binary_unavailable!("git", "CodeTracer M0 REST E2E requires git worktrees");

    let temp = TempDir::new().context("create temp repo")?;
    let repo = temp.path().join("repo");
    fs::create_dir_all(&repo)?;
    let head = seed_git_repo(&repo)?;
    let scenario = scenarios_dir().join("e2e").join("codetracer_contract_worktree_ct_command.yaml");

    let mut harness = RestTaskHarnessBuilder::new(scenario)
        .working_dir(repo.clone())
        .working_copy_mode("git_worktree")
        .commit_hash(head)
        .timeout(Duration::from_secs(90))
        .prompt("Modify the seeded app, add feature evidence, then run the session ct command.")
        .build()
        .await?;

    let events = harness.send_prompt("start CodeTracer M0 contract scenario").await?;
    assert_completed(&events);
    assert_tool_execution(&events);

    let worktree = harness
        .worktree_path()
        .cloned()
        .context("git_worktree mode should provision a separate worktree")?;
    assert_ne!(
        worktree, repo,
        "git_worktree must not run in the source repository"
    );
    assert!(
        worktree.join("feature-note.txt").exists(),
        "agent-created file should exist in the provisioned worktree"
    );
    assert!(
        !repo.join("feature-note.txt").exists(),
        "agent-created file must not leak back into the source repo"
    );
    assert_eq!(
        fs::read_to_string(repo.join("src/app.txt"))?,
        "base line\n",
        "source repo file should stay unchanged under git_worktree isolation"
    );

    let session_id = harness.session_id().context("session id should be available")?.to_string();
    let client = harness.rest_client().context("REST client should be available")?.clone();

    let session = client.get_session(&session_id).await?;
    assert_eq!(
        session.workspace.snapshot_provider, "git_worktree",
        "session should retain the requested CodeTracer worktree mode"
    );
    assert_eq!(
        PathBuf::from(&session.workspace.mount_path),
        worktree,
        "session workspace path should point at the provisioned worktree"
    );

    let history = client.get_session_events_history(&session_id, Some(200)).await?;
    assert!(
        history_contains_ct_command(&history),
        "durable event history should include the ct command as normal tool execution; history={history:#}"
    );

    let files = client
        .list_session_files(
            &session_id,
            Some(&ListSessionFilesQuery {
                per_page: Some(100),
                ..ListSessionFilesQuery::default()
            }),
        )
        .await?;
    let changed_paths: Vec<_> = files.items.iter().map(|file| file.path.as_str()).collect();
    assert!(
        changed_paths.contains(&"src/app.txt") && changed_paths.contains(&"feature-note.txt"),
        "session changed-file list should include modified and added files; got {changed_paths:?}"
    );

    let app_metadata = client.get_session_file_metadata(&session_id, "src/app.txt", None).await?;
    assert_eq!(app_metadata.status, "modified");
    assert!(!app_metadata.binary);

    let feature = client.read_session_file(&session_id, "feature-note.txt").await?;
    assert_eq!(
        String::from_utf8(feature.bytes)?,
        "CodeTracer worktree integration evidence\n"
    );

    let app_diff = client
        .diff_session_file(
            &session_id,
            "src/app.txt",
            Some(&SessionFileDiffQuery {
                context: Some(3),
                ..SessionFileDiffQuery::default()
            }),
        )
        .await?;
    assert!(
        app_diff.diff.contains(" base line"),
        "diff should include original line as context; diff={}",
        app_diff.diff
    );
    assert!(
        app_diff.diff.contains("+agent update for codetracer"),
        "diff should include agent update"
    );

    let feature_diff = client
        .diff_session_file(
            &session_id,
            "feature-note.txt",
            Some(&SessionFileDiffQuery {
                context: Some(3),
                ..SessionFileDiffQuery::default()
            }),
        )
        .await?;
    assert_eq!(feature_diff.status, "added");
    assert!(
        feature_diff.diff.contains("new file mode")
            && feature_diff.diff.contains("+++ b/feature-note.txt")
            && feature_diff.diff.contains("+CodeTracer worktree integration evidence"),
        "added file diff should prove a real unified diff for the untracked file; diff={}",
        feature_diff.diff
    );

    let base_url = harness.base_url().context("REST base URL should be available")?;
    let session_diff: Value = reqwest::Client::new()
        .get(format!("{base_url}/api/v1/sessions/{session_id}/diff"))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let session_diff_text = session_diff
        .get("diff")
        .and_then(Value::as_str)
        .context("session diff response should include a string diff field")?;
    assert!(
        session_diff_text.contains("diff --git a/src/app.txt b/src/app.txt")
            && session_diff_text.contains("+agent update for codetracer")
            && session_diff_text.contains("diff --git a/feature-note.txt b/feature-note.txt")
            && session_diff_text.contains("new file mode")
            && session_diff_text.contains("+CodeTracer worktree integration evidence"),
        "session diff should include actual unified diff content for modified and added files; diff={session_diff_text}"
    );

    let worktree_status = run_git(&worktree, &["status", "--porcelain=v1"])?;
    assert!(
        worktree_status.lines().any(|line| line == "?? feature-note.txt"),
        "REST diff reads must not permanently stage untracked files in the worktree; status={worktree_status:?}"
    );

    harness.cleanup().await?;
    info!("CodeTracer M0 REST E2E contract passed for session {session_id}");
    Ok(())
}
