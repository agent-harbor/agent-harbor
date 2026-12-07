// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Every test in this file wires up unix-only APIs (std::os::unix,
// PermissionsExt, UnixStream, tokio::net::UnixStream, libc mmap/iovec);
// nothing here runs on Windows in practice, so gate the whole test
// target on unix to keep the Windows workspace build green.
#![cfg(unix)]

//! CodeTracer M0 Agent Harbor REST integration proof.
//!
//! Spec references:
//! - `docs/contributors/Designing-Automated-Tests.md`
//! - `tests/unified-e2e/Unified-E2E-Test-Design.md`
//! - `tests/unified-e2e/Complete-REST-Scenario-Contract.md`
//! - `specs/Scenario-Format.md`
//! - `specs/REST-Service/API.md`
//! - `specs/Session-Events.md`
//! - `specs/Workspaces.md`
//! - `specs/Composable-Branch-Agent-Workflow.md`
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
    workspace_binaries::resolve_or_build_binary,
};
use ah_process_output::ReliableOutput;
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
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};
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
        .reliable_output()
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

fn seed_git_repo_for_m1(repo: &Path) -> Result<String> {
    fs::create_dir_all(repo)?;
    fs::write(repo.join("keep.txt"), "keep base\n")?;
    fs::write(repo.join("delete-me.txt"), "delete base\n")?;
    fs::write(repo.join("old-name.txt"), "renamed base\n")?;

    run_git(repo, &["init", "-b", "main"])?;
    run_git(repo, &["config", "user.email", "test@test.local"])?;
    run_git(repo, &["config", "user.name", "Test User"])?;
    run_git(repo, &["config", "commit.gpgsign", "false"])?;
    run_git(repo, &["add", "."])?;
    run_git(repo, &["commit", "-m", "Initial CodeTracer M1 fixture"])?;
    run_git(repo, &["rev-parse", "HEAD"])
}

fn seed_git_repo_for_m7(repo: &Path) -> Result<String> {
    fs::create_dir_all(repo.join("src"))?;
    fs::write(
        repo.join("src/feature.nim"),
        "proc featureValue*(): int =\n  1\n",
    )?;
    fs::write(
        repo.join("feature_test.nim"),
        "import src/feature\n\ndoAssert featureValue() == 1\n",
    )?;

    run_git(repo, &["init", "-b", "main"])?;
    run_git(repo, &["config", "user.email", "test@test.local"])?;
    run_git(repo, &["config", "user.name", "Test User"])?;
    run_git(repo, &["config", "commit.gpgsign", "false"])?;
    run_git(repo, &["add", "."])?;
    run_git(repo, &["commit", "-m", "Initial CodeTracer M7 fixture"])?;
    run_git(repo, &["rev-parse", "HEAD"])
}

fn apply_m1_worktree_edge_changes(worktree: &Path) -> Result<()> {
    fs::remove_file(worktree.join("delete-me.txt")).context("delete tracked file")?;
    run_git(worktree, &["mv", "old-name.txt", "renamed-name.txt"])?;
    fs::write(
        worktree.join("renamed-name.txt"),
        "renamed base\nrenamed extra\n",
    )?;
    fs::write(worktree.join("blob.bin"), [0, 159, 146, 150, 255, 10])?;

    let mut large = String::new();
    for i in 0..240 {
        large.push_str(&format!("large line {i:03}\n"));
    }
    fs::write(worktree.join("large.txt"), large)?;
    Ok(())
}

async fn raw_http_get_status(base_url: &str, path: &str) -> Result<reqwest::StatusCode> {
    let authority = base_url
        .strip_prefix("http://")
        .with_context(|| format!("test server URL is not http: {base_url}"))?;
    let mut stream = TcpStream::connect(authority).await?;
    let request = format!("GET {path} HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).await?;

    let mut response = Vec::new();
    stream.read_to_end(&mut response).await?;
    let response = String::from_utf8_lossy(&response);
    let status = response
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .context("raw response did not include a status line")?
        .parse::<u16>()?;

    Ok(reqwest::StatusCode::from_u16(status)?)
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

fn history_events(value: &Value) -> Vec<&Value> {
    value
        .get("events")
        .and_then(Value::as_array)
        .map(|events| events.iter().collect())
        .unwrap_or_default()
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

fn assert_m7_evidence_tool_execution(events: &[TestEvent]) {
    let tool_events: Vec<_> = events
        .iter()
        .filter(|event| {
            matches!(
                event,
                TestEvent::ToolUse { .. } | TestEvent::ToolResult { .. }
            )
        })
        .collect();
    let execution_id = events.iter().find_map(|event| match event {
        TestEvent::ToolUse {
            name,
            args,
            execution_id,
            ..
        } if name == "runCmd" && args.to_string().contains("ct agent evidence") => {
            Some(execution_id.as_str())
        }
        _ => None,
    });
    let result_seen = execution_id.is_some_and(|execution_id| {
        events.iter().any(|event| {
            matches!(
                event,
                TestEvent::ToolResult { output, execution_id: result_id, .. }
                    if result_id == execution_id
                        && output.contains("ct agent evidence recorded trace-m7-001")
            )
        })
    });

    assert!(
        execution_id.is_some(),
        "M7 ct agent evidence ToolUse must be surfaced in scenario events; tool_events={tool_events:#?}"
    );
    assert!(
        result_seen,
        "M7 ct agent evidence ToolResult must be surfaced in scenario events; tool_events={tool_events:#?}"
    );
}

fn history_contains_m7_evidence_command(history: &Value) -> bool {
    let text = decoded_history_text(history).join("\n");
    text.contains("ct agent evidence") && text.contains("ct agent evidence recorded trace-m7-001")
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

/// Proves the M7 GUI scenario includes and runs the session-scoped CodeTracer
/// evidence command as ordinary Agent Harbor scenario tool execution.
///
/// @tag codetracer
/// @tag e2e
/// @tag integration
/// @tag rest
/// @tag git_worktree
/// @tag scenario
/// @spec specs/Scenario-Format.md
/// @spec specs/Session-Events.md
/// @spec docs/contributors/Designing-Automated-Tests.md
#[tokio::test]
async fn e2e_codetracer_m7_worktree_scenario_runs_ct_agent_evidence_command() -> Result<()> {
    init_tracing();
    skip_if_binary_unavailable!("mock-agent", "CodeTracer M7 REST E2E requires mock-agent");
    skip_if_binary_unavailable!("git", "CodeTracer M7 REST E2E requires git worktrees");
    skip_if_binary_unavailable!(
        "nim",
        "CodeTracer M7 REST E2E requires Nim for feature_test.nim"
    );

    let temp = TempDir::new().context("create temp repo")?;
    let repo = temp.path().join("repo");
    let head = seed_git_repo_for_m7(&repo)?;
    let scenario = scenarios_dir().join("e2e").join("codetracer_m7_worktree_feature.yaml");

    let mut harness = RestTaskHarnessBuilder::new(scenario)
        .working_dir(repo.clone())
        .working_copy_mode("git_worktree")
        .commit_hash(head)
        .timeout(Duration::from_secs(120))
        .prompt("Run the CodeTracer M7 worktree feature scenario.")
        .build()
        .await?;

    let events = harness.send_prompt("start CodeTracer M7 scenario").await?;
    assert_completed(&events);
    assert_m7_evidence_tool_execution(&events);

    let worktree = harness
        .worktree_path()
        .cloned()
        .context("git_worktree mode should provision a separate worktree")?;
    assert_ne!(worktree, repo, "M7 must exercise an isolated git worktree");
    assert_eq!(
        fs::read_to_string(repo.join("src/feature.nim"))?,
        "proc featureValue*(): int =\n  1\n",
        "source repo file should stay unchanged under git_worktree isolation"
    );
    // The scenario scripts the evidence line as stdout, so the assertions on
    // events and history above hold even when no command runs. The worktree
    // is what only a real run changes.
    assert_eq!(
        fs::read_to_string(worktree.join("src/feature.nim"))?,
        "proc featureValue*(): int =\n  42\n",
        "the edit-and-test runCmd must run in the session's worktree"
    );
    assert!(
        worktree.join(".codetracer/agent-evidence-argv.txt").exists(),
        "the ct agent evidence runCmd must run in the session's worktree"
    );

    let session_id = harness.session_id().context("session id should be available")?.to_string();
    let client = harness.rest_client().context("REST client should be available")?.clone();
    let history = client.get_session_events_history(&session_id, Some(200)).await?;
    assert!(
        history_contains_m7_evidence_command(&history),
        "durable Agent Harbor event history should include M7 ct agent evidence as normal tool execution; history={history:#}"
    );

    harness.cleanup().await?;
    Ok(())
}

/// The REST server `codetracer_m7_rest_server` runs for CodeTracer's GUI
/// scenarios (`RealAgentDependencies`: the server is the ACP client of the
/// mock agent it spawns) executes a scenario `runCmd` for real in the
/// session's git worktree, and keeps the command's output in the session
/// history.
///
/// The test drives the same dependencies the binary wires up, through the
/// same REST request CodeTracer sends, with a fixture whose command is spelled
/// `command:` and has no scripted stdout. Before the fix the bridge advertised
/// no terminal capability and answered `terminal/create` as an unknown method,
/// and mock-agent read only `cmd:`, so the command never ran: the worktree kept
/// `featureValue` at 1 and no output reached the history. The command sleeps
/// long enough for the agent's `terminal/output` polls to reach request id 3,
/// which the bridge used to mistake for the response to its `session/prompt`,
/// leaving the session running forever.
///
/// The agent's prompt turn ends with a `stopReason`, which is a wait for the
/// operator and never a completion (Agent Session Supervision SS-11, operator
/// decision 2026-11-21): the bridge parks the session as awaiting input and
/// keeps the agent running, so the test waits for that park, not for a final
/// status.
///
/// @tag codetracer
/// @tag e2e
/// @tag integration
/// @tag rest
/// @tag git_worktree
/// @spec specs/Scenario-Format.md
/// @spec specs/REST-Service/API.md
/// @spec specs/Workspaces.md
#[tokio::test]
async fn e2e_codetracer_m7_real_agent_server_runs_runcmd_in_git_worktree() -> Result<()> {
    use ah_domain_types::{AcpLaunchCommand, AgentChoice, AgentSoftware, AgentSoftwareBuild};
    use ah_rest_api_contract::{
        CreateTaskRequest, OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
    };
    use ah_rest_client::{RestClient, auth::AuthConfig};
    use ah_rest_server::{Server, config::ServerConfig, mock_dependencies::RealAgentDependencies};

    init_tracing();
    skip_if_binary_unavailable!("git", "CodeTracer M7 real-agent E2E requires git worktrees");
    let mock_agent = resolve_or_build_binary("mock-agent")?;
    // `ah branch create` provisions the worktree; `ah_full_path` finds the
    // workspace build next to this test's `deps/` directory.
    resolve_or_build_binary("ah")?;

    let temp = TempDir::new().context("create temp repo")?;
    let repo = temp.path().join("repo");
    let head = seed_git_repo_for_m7(&repo)?;
    let scenario = scenarios_dir().join("e2e").join("codetracer_m7_real_agent_runcmd.yaml");

    // The dependencies `codetracer_m7_rest_server` builds.
    let server_dir = TempDir::new().context("create server working dir")?;
    let mut config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("valid bind address"),
        enable_cors: true,
        ..Default::default()
    };
    config.database_path = ":memory:".to_string();
    let deps = RealAgentDependencies::new(config.clone(), server_dir.path().to_path_buf()).await?;
    let server = Server::with_state(config, deps.into_state()).await?;
    let bound = server.bind().await?;
    let base_url = format!("http://{}", bound.local_addr());
    let server_task = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let client = RestClient::from_url(&base_url, AuthConfig::default())?;
    let request = CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "Make featureValue return 42.".to_string(),
        repo: RepoConfig {
            mode: RepoMode::Git,
            url: Some(url::Url::parse(&format!("file://{}", repo.display()))?),
            branch: Some("main".to_string()),
            commit: Some(head),
        },
        runtime: RuntimeConfig {
            runtime_type: RuntimeType::Local,
            devcontainer_path: None,
            resources: None,
        },
        workspace: None,
        workspace_path: Some(repo.to_string_lossy().to_string()),
        working_copy_mode: Some("git_worktree".to_string()),
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Acp,
                version: "test".to_string(),
            },
            model: "test-model".to_string(),
            count: 1,
            settings: std::collections::HashMap::new(),
            display_name: Some("CodeTracer M7 mock agent".to_string()),
            // As CodeTracer launches it: no `ah show-sandbox-execution`
            // follower, so the bridge runs the command itself.
            acp_stdio_launch_command: Some(AcpLaunchCommand {
                binary: mock_agent,
                args: vec![
                    "--disable-follower".to_string(),
                    "--scenario".to_string(),
                    scenario.to_string_lossy().to_string(),
                ],
            }),
            tier: None,
        }],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: OutputConfig::default(),
        task_executor: None,
        extensions: None,
        manager: None,
        labels: std::collections::HashMap::new(),
        webhooks: vec![],
        fleet: None,
        from_snapshot: None,
        context_files: None,
        task_context_files: None,
        with_desktop: None,
        allow_desktop_sharing: false,
        parent_session_id: None,
        requires: Vec::new(),
        origin: None,
        sub_session_launch: None,
        priority: None,
        origin_front_end: None,
        allowed_tools: None,
        completion_criteria: None,
    };
    let response = client.create_task(&request).await?;
    let session_id = response.session_ids.first().context("task returned no session")?.clone();

    // The turn end parks the session (SS-11); a final status before it would
    // be the agent failing, which the assertions below report.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(90);
    // The session's changed files while it runs, as CodeTracer's Agent
    // Workspace lists them: measured from the session's Git launch baseline.
    let mut changed_while_running: Vec<Vec<String>> = Vec::new();
    let session = loop {
        let session = client.get_session(&session_id).await?;
        if session.activity.awaiting_input || session.status.is_terminal() {
            break session;
        }
        if let Ok(files) = client.list_session_files(&session_id, None).await {
            changed_while_running.push(files.items.into_iter().map(|file| file.path).collect());
        }
        if tokio::time::Instant::now() > deadline {
            bail!(
                "session {session_id} neither awaited input after its turn nor ended; last status \
                 {:?}",
                session.status
            );
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    let worktree = PathBuf::from(&session.workspace.mount_path);
    let history = client.get_session_events_history(&session_id, Some(200)).await?;
    let history_text = decoded_history_text(&history).join("\n");
    // A finished session's changed files, as CodeTracer lists them once it
    // ends: answered from the session's frozen end, which the server records
    // when the session reaches its terminal status.
    let changed_after_end = client
        .list_session_files(&session_id, None)
        .await
        .map(|files| files.items.into_iter().map(|file| file.path).collect::<Vec<_>>())
        .map_err(|error| error.to_string());

    let feature = fs::read_to_string(worktree.join("src/feature.nim"));
    let source = fs::read_to_string(repo.join("src/feature.nim"))?;

    let _ = Command::new("git")
        .args(["worktree", "remove", "--force"])
        .arg(&worktree)
        .current_dir(&repo)
        .reliable_output();
    server_task.abort();

    assert!(
        session.status == ah_rest_api_contract::SessionStatus::Running
            && session.activity.awaiting_input,
        "once the agent answers session/prompt the session must wait for the operator, still \
         running and never completed (SS-11): status {:?}, awaiting input {}",
        session.status,
        session.activity.awaiting_input
    );
    assert_ne!(
        worktree, repo,
        "the session must run in an isolated git worktree"
    );
    assert_eq!(
        feature.with_context(|| format!("read {}/src/feature.nim", worktree.display()))?,
        "proc featureValue*(): int =\n  42\n",
        "the runCmd must run in the session's git worktree (status {:?})",
        session.status
    );
    assert_eq!(
        source, "proc featureValue*(): int =\n  1\n",
        "the source repository must stay unchanged under git_worktree isolation"
    );
    assert!(
        history_text.contains("feature value computed 42"),
        "the command's real output must reach the session history; history={history:#}"
    );
    // The launch baseline is the worktree as provisioned, before the agent
    // ran: recorded after the agent had started, it already held the edit,
    // and `src/feature.nim` was missing from the session's changes.
    assert!(
        changed_while_running
            .iter()
            .any(|files| files.iter().any(|path| path == "src/feature.nim")),
        "the running session's changed files must include the agent's edit; \
         lists seen while it ran: {changed_while_running:?}"
    );
    let changed_after_end = changed_after_end.map_err(|error| {
        anyhow::anyhow!("the finished session's changed files must be listed: {error}")
    })?;
    assert!(
        changed_after_end.iter().any(|path| path == "src/feature.nim"),
        "the finished session's changed files must include the agent's edit; \
         files={changed_after_end:?}"
    );
    Ok(())
}

/// Verifies the CodeTracer-required Agent Harbor REST behavior at the existing
/// REST E2E integration layer.
///
/// @tag codetracer
/// @tag e2e
/// @tag integration
/// @tag rest
/// @tag git_worktree
/// @spec specs/REST-Service/API.md
/// @spec specs/Session-Events.md
/// @spec specs/Workspaces.md
/// @spec specs/Scenario-Format.md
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

/// Hardens the CodeTracer-required git_worktree changed-file contract at the
/// existing REST E2E integration layer.
///
/// @tag codetracer
/// @tag e2e
/// @tag integration
/// @tag rest
/// @tag git_worktree
/// @tag session_files
/// @tag reconnect
/// @spec specs/REST-Service/API.md
/// @spec tests/unified-e2e/Complete-REST-Scenario-Contract.md
#[tokio::test]
async fn e2e_codetracer_contract_worktree_file_edges_reconnect_and_client_methods() -> Result<()> {
    use futures::StreamExt;

    init_tracing();
    skip_if_binary_unavailable!("mock-agent", "CodeTracer M1 REST E2E requires mock-agent");
    skip_if_binary_unavailable!("git", "CodeTracer M1 REST E2E requires git worktrees");

    let temp = TempDir::new().context("create temp repo")?;
    let repo = temp.path().join("repo");
    let head = seed_git_repo_for_m1(&repo)?;
    let scenario = scenarios_dir().join("e2e").join("codetracer_contract_worktree_file_edges.yaml");

    let mut harness = RestTaskHarnessBuilder::new(scenario)
        .working_dir(repo.clone())
        .working_copy_mode("git_worktree")
        .commit_hash(head)
        .timeout(Duration::from_secs(90))
        .prompt("Exercise CodeTracer M1 worktree file edge cases.")
        .build()
        .await?;

    let events = harness.send_prompt("start CodeTracer M1 contract scenario").await?;
    assert_completed(&events);

    let worktree = harness
        .worktree_path()
        .cloned()
        .context("git_worktree mode should provision a separate worktree")?;
    assert_ne!(worktree, repo, "M1 must exercise an isolated git worktree");
    assert!(
        !repo.join("large.txt").exists() && !repo.join("blob.bin").exists(),
        "agent-created edge-case files must not leak back into source repo"
    );
    apply_m1_worktree_edge_changes(&worktree)?;

    let session_id = harness.session_id().context("session id should be available")?.to_string();
    let client = harness.rest_client().context("REST client should be available")?.clone();

    let session = client.get_session(&session_id).await?;
    assert_eq!(session.workspace.snapshot_provider, "git_worktree");
    assert_eq!(PathBuf::from(&session.workspace.mount_path), worktree);
    let task_id = harness.task_id().context("task id should be available")?.to_string();

    let task = client.get_task(&task_id).await?;
    assert_eq!(task.id, task_id);
    let task_sessions = client.get_task_sessions(&task_id).await?;
    assert!(
        task_sessions.sessions.iter().any(|session| session.id == session_id),
        "task sessions should include the CodeTracer session: {task_sessions:?}"
    );
    let _milestones = client.get_task_milestones(&task_id).await?;
    let info = client.get_session_info(&session_id).await?;
    assert_eq!(info.id, session_id);
    assert_eq!(
        info.workspace_path.as_deref(),
        Some(worktree.to_string_lossy().as_ref()),
        "CodeTracer relies on session-info exposing the isolated workspace path"
    );
    assert_eq!(
        info.working_copy_mode.as_deref(),
        Some("git_worktree"),
        "CodeTracer relies on session-info exposing the worktree isolation mode"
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
    let by_path = files
        .items
        .iter()
        .map(|file| (file.path.as_str(), file))
        .collect::<std::collections::HashMap<_, _>>();
    for path in ["blob.bin", "delete-me.txt", "large.txt", "renamed-name.txt"] {
        assert!(
            by_path.contains_key(path),
            "changed-file list should include {path}; files={:?}",
            files.items
        );
    }
    assert_eq!(by_path["delete-me.txt"].status, "deleted");
    assert_eq!(by_path["delete-me.txt"].size_bytes, None);
    assert_eq!(by_path["blob.bin"].status, "added");
    assert!(by_path["blob.bin"].binary);
    assert_eq!(
        by_path["blob.bin"].content_type.as_deref(),
        Some("application/octet-stream")
    );
    assert_eq!(by_path["renamed-name.txt"].status, "renamed");
    assert_eq!(
        by_path["renamed-name.txt"].old_path.as_deref(),
        Some("old-name.txt")
    );

    let large_range = client
        .read_session_file_with_range(&session_id, "large.txt", Some("bytes=0-31"), None)
        .await?;
    assert_eq!(large_range.status, reqwest::StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        large_range.bytes.as_slice(),
        b"large line 000\nlarge line 001\nla"
    );
    assert_eq!(
        large_range.content_range.as_deref(),
        Some("bytes 0-31/3600")
    );
    assert_eq!(large_range.accept_ranges.as_deref(), Some("bytes"));
    assert_eq!(large_range.session_id.as_deref(), Some(session_id.as_str()));
    assert_eq!(large_range.path.as_deref(), Some("large.txt"));

    let deleted_content = reqwest::Client::new()
        .get(format!(
            "{}/api/v1/sessions/{}/files/content/delete-me.txt",
            harness.base_url().context("base URL")?,
            session_id
        ))
        .send()
        .await?;
    assert_eq!(deleted_content.status(), reqwest::StatusCode::NOT_FOUND);

    let blob = client.read_session_file(&session_id, "blob.bin").await?;
    assert_eq!(blob.status, reqwest::StatusCode::OK);
    assert_eq!(blob.bytes, vec![0, 159, 146, 150, 255, 10]);
    assert_eq!(
        blob.content_type.as_deref(),
        Some("application/octet-stream")
    );

    let rename_diff = client.diff_session_file(&session_id, "renamed-name.txt", None).await?;
    assert_eq!(rename_diff.status, "renamed");
    assert_eq!(rename_diff.old_path.as_deref(), Some("old-name.txt"));
    assert!(
        rename_diff.diff.contains("diff --git a/old-name.txt b/renamed-name.txt")
            && rename_diff.diff.contains("+++ b/renamed-name.txt")
            && rename_diff.diff.contains("+renamed extra"),
        "rename diff should include old/new paths and content changes: {}",
        rename_diff.diff
    );

    let deleted_diff = client.diff_session_file(&session_id, "delete-me.txt", None).await?;
    assert_eq!(deleted_diff.status, "deleted");
    assert!(deleted_diff.diff.contains("deleted file mode"));
    assert!(deleted_diff.diff.contains("-delete base"));

    let blob_diff = client.diff_session_file(&session_id, "blob.bin", None).await?;
    assert!(blob_diff.binary);
    assert!(
        blob_diff.diff.contains("diff --git a/blob.bin b/blob.bin")
            && (blob_diff.diff.contains("Binary files")
                || blob_diff.diff.contains("GIT binary patch")),
        "binary diff should preserve binary diff data for blob.bin: {}",
        blob_diff.diff
    );

    let large_diff = client.diff_session_file(&session_id, "large.txt", None).await?;
    assert_eq!(large_diff.status, "added");
    assert_eq!(large_diff.lines_added, 240);
    assert!(
        large_diff.diff.contains("+large line 000") && large_diff.diff.contains("+large line 239"),
        "large per-file diff should not be unexpectedly truncated: {}",
        large_diff.diff
    );

    let session_diff = client.diff_session(&session_id).await?;
    assert_eq!(session_diff.subject.id, session_id);
    assert!(session_diff.files_changed >= 4);
    assert!(
        session_diff.diff.contains("diff --git a/large.txt b/large.txt")
            && session_diff.diff.contains("+large line 239")
            && session_diff.diff.contains("diff --git a/old-name.txt b/renamed-name.txt")
            && session_diff.diff.contains("diff --git a/blob.bin b/blob.bin")
            && (session_diff.diff.contains("Binary files")
                || session_diff.diff.contains("GIT binary patch")),
        "whole-session diff should contain large, rename, and binary changes: {}",
        session_diff.diff
    );

    let base_url = harness.base_url().context("REST base URL should be available")?;
    for endpoint in ["files/content", "files", "diff"] {
        for unsafe_path in ["%2e%2e/keep.txt", "%2Fetc%2Fpasswd", "dir%5Ckeep.txt"] {
            let status = raw_http_get_status(
                &base_url,
                &format!("/api/v1/sessions/{session_id}/{endpoint}/{unsafe_path}"),
            )
            .await?;
            assert_eq!(
                status,
                reqwest::StatusCode::BAD_REQUEST,
                "unsafe path {unsafe_path} should be rejected by {endpoint}"
            );
        }
    }

    let history = client.get_session_events_history(&session_id, Some(200)).await?;
    let total_count = history
        .get("totalCount")
        .or_else(|| history.get("total_count"))
        .and_then(Value::as_u64)
        .context("history should expose total count")? as usize;
    let history_text = decoded_history_text(&history).join("\n");
    assert!(
        history_text.contains("codetracer-m1-worktree-edits")
            || history_text.contains("M1 worktree edge edits complete"),
        "history rebuild should include the M1 tool execution; history={history:#}"
    );

    let cursor = total_count.saturating_sub(1);
    let mut replay = client.stream_session_events_after(&session_id, Some(cursor)).await?;
    let replayed = tokio::time::timeout(Duration::from_secs(5), replay.next())
        .await
        .context("timed out waiting for replayed SSE event after cursor")?
        .context("SSE replay stream ended before replaying event")??;
    let replayed_json = serde_json::to_value(&replayed)?;
    assert!(
        !history_events(&history).is_empty() && !replayed_json.is_null(),
        "cursor-based SSE reconnect should replay at least one durable event"
    );

    harness.cleanup().await?;
    info!("CodeTracer M1 REST E2E contract passed for session {session_id}");
    Ok(())
}
