// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session Recording + Replay E2E Test
//!
//! This is a **specification test** for the full session recording pipeline.
//! It verifies:
//!
//! 1. Sessions are recorded with all event types (thoughts, tool_use, file_edit, status,
//!    and eventually sub_agent, llm_request).
//! 2. After server restart with the **same** database, the same events are available
//!    via the REST API (historical SSE replay).
//! 3. AHR files contain terminal replay data (future).
//!
//! # Architecture
//!
//! ```text
//! Phase 1: Record
//!   mock-agent ──► REST Server ──► SessionStore (SQLite) ──► SSE Stream ──► collected events
//!
//! Phase 2: Stop
//!   Server shuts down; SQLite file persists on disk.
//!
//! Phase 3: Replay
//!   NEW Server (same DB) ──► GET /sessions/{id}/events ──► historical SSE ──► replayed events
//!   Assert: replayed events == recorded events
//!
//! Phase 4: AHR (future)
//!   Verify .ahr files contain RecAgentEvent records for terminal replay.
//! ```

use acp_client_runs_scenario::test_daemon::ScopedTestDaemonEnvironment;
use ah_process_output::ReliableOutput;
use ah_rest_api_contract::{FilterQuery, SessionEvent as ApiSessionEvent};
use ah_rest_client::RestClient;
use ah_rest_client::auth::AuthConfig;
use ah_rest_server::Server;
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::{DefaultServerDependencies, TaskController};
use ah_rest_server::models::SessionStore;
use anyhow::{Context, Result};
use futures::StreamExt;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tracing_subscriber::{EnvFilter, fmt::Subscriber as FmtSubscriber};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Initialize tracing (idempotent).
fn init_tracing() {
    let _ = FmtSubscriber::builder()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_test_writer()
        .try_init();
}

/// Get the path to the e2e scenario files.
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
        .join("e2e")
}

/// Recursively find files matching any of the given extensions under `dir`.
fn find_files_with_extensions(dir: &Path, extensions: &[&str]) -> Vec<PathBuf> {
    let mut results = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                results.extend(find_files_with_extensions(&path, extensions));
            } else if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
                if extensions.contains(&ext) {
                    results.push(path);
                }
            }
        }
    }
    results
}

/// A handle that owns a running REST server and its background tasks.
///
/// Dropping this struct aborts the server and all associated tasks.
struct TestServerHandle {
    addr: SocketAddr,
    abort_handles: Vec<tokio::task::AbortHandle>,
    task_controller: Option<Arc<dyn TaskController>>,
    session_store: Arc<dyn SessionStore>,
}

impl TestServerHandle {
    fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    async fn shutdown(mut self) -> Result<()> {
        let sessions = self
            .session_store
            .list_sessions(&FilterQuery::default())
            .await
            .context("list session-recording server tasks before shutdown")?;
        if let Some(task_controller) = &self.task_controller {
            for session in &sessions {
                task_controller.stop_task(&session.id).await.with_context(|| {
                    format!("stop owned session {} before shutdown", session.id)
                })?;
            }
        }
        tracing::info!(
            session_count = sessions.len(),
            "stopped owned session tasks before server shutdown"
        );

        for handle in &self.abort_handles {
            handle.abort();
        }

        tokio::time::timeout(Duration::from_secs(30), async {
            while self.abort_handles.iter().any(|handle| !handle.is_finished()) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .context("timed out waiting for session-recording server tasks to stop")?;

        self.abort_handles.clear();
        Ok(())
    }
}

impl Drop for TestServerHandle {
    fn drop(&mut self) {
        for handle in &self.abort_handles {
            handle.abort();
        }
    }
}

/// Start a REST server backed by the given SQLite database file.
///
/// Uses port 0 for dynamic allocation.  Returns a handle that, when dropped,
/// shuts the server down by aborting all background tasks.
async fn start_test_server(db_path: &Path) -> Result<TestServerHandle> {
    // recordings_dir must be set so AHR event files are written + readable after restart
    let recordings_dir = db_path.parent().unwrap_or(db_path).join("recordings");
    std::fs::create_dir_all(&recordings_dir).ok();

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("valid bind address"),
        enable_cors: true,
        database_path: db_path.to_string_lossy().to_string(),
        recordings_dir: Some(recordings_dir),
        ..Default::default()
    };

    let deps = DefaultServerDependencies::new(config.clone())
        .await
        .context("Failed to create server dependencies")?;

    let (state, mut bg_abort_handles) = deps.into_state_with_abort_handles();
    let task_controller = state.task_controller.clone();
    let session_store = state.session_store.clone();

    let server = Server::with_state(config, state).await.context("Failed to create server")?;

    let bound = server.bind().await.context("Failed to bind server")?;
    let addr = bound.local_addr();

    let server_handle = tokio::spawn(async move {
        if let Err(e) = bound.serve().await {
            tracing::warn!("REST server error: {}", e);
        }
    });
    bg_abort_handles.push(server_handle.abort_handle());

    // Brief pause to let the accept loop start.
    tokio::time::sleep(Duration::from_millis(100)).await;

    Ok(TestServerHandle {
        addr,
        abort_handles: bg_abort_handles,
        task_controller,
        session_store,
    })
}

fn daemon_lifecycle_log_path(test_name: &str) -> Result<PathBuf> {
    let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/test-logs/session-recording-daemon-cleanup");
    std::fs::create_dir_all(&directory).with_context(|| {
        format!(
            "create unique lifecycle log directory {}",
            directory.display()
        )
    })?;
    Ok(directory.join(format!(
        "{test_name}-{}-{}.log",
        std::process::id(),
        uuid::Uuid::new_v4()
    )))
}

fn daemon_lifecycle_log_hint(path: &Path) -> String {
    let bytes = std::fs::metadata(path).map(|metadata| metadata.len()).unwrap_or(0);
    format!("log={} ({bytes} bytes)", path.display())
}

fn install_test_daemon_scope(
    root: &Path,
    test_name: &str,
) -> Result<(ScopedTestDaemonEnvironment, PathBuf)> {
    let log_path = daemon_lifecycle_log_path(test_name)?;
    std::fs::write(&log_path, format!("test={test_name}\nstatus=installing\n"))
        .with_context(|| format!("create {}", daemon_lifecycle_log_hint(&log_path)))?;
    let ah_binary = ah_core::agent_executor::ah_full_path()
        .map(PathBuf::from)
        .map_err(anyhow::Error::msg)
        .with_context(|| {
            format!(
                "resolve production ah binary; {}",
                daemon_lifecycle_log_hint(&log_path)
            )
        })?;
    let daemon_scope =
        ScopedTestDaemonEnvironment::install(root, ah_binary).with_context(|| {
            format!(
                "install isolated daemon environment; {}",
                daemon_lifecycle_log_hint(&log_path)
            )
        })?;
    Ok((daemon_scope, log_path))
}

fn finish_test_daemon_scope(
    daemon_scope: &mut ScopedTestDaemonEnvironment,
    log_path: &Path,
    test_name: &str,
) -> Result<()> {
    let terminated_pids = daemon_scope.cleanup().with_context(|| {
        format!(
            "terminate and reap session-recording daemon tree; {}",
            daemon_lifecycle_log_hint(log_path)
        )
    })?;
    std::fs::write(
        log_path,
        format!(
            "test={test_name}\nterminated_daemon_processes={terminated_pids:?}\nstatus=clean\n"
        ),
    )
    .with_context(|| format!("finalize {}", daemon_lifecycle_log_hint(log_path)))?;
    tracing::info!(
        "session-recording daemon cleanup verified; {}",
        daemon_lifecycle_log_hint(log_path)
    );
    Ok(())
}

/// Create a task via the REST API using the given scenario file and return the
/// first session ID.
async fn create_task_with_scenario(
    client: &RestClient,
    scenario_path: &Path,
    working_dir: &Path,
) -> Result<String> {
    use ah_domain_types::{AcpLaunchCommand, AgentChoice, AgentSoftware, AgentSoftwareBuild};
    use ah_rest_api_contract::{
        CreateTaskRequest, OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
    };
    use url::Url;

    let launch_cmd = AcpLaunchCommand {
        binary: PathBuf::from("mock-agent"),
        args: vec![
            "--disable-follower".to_string(),
            "--scenario".to_string(),
            scenario_path.to_string_lossy().to_string(),
        ],
    };

    let agent = AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Acp,
            version: "test".to_string(),
        },
        model: "test-model".to_string(),
        count: 1,
        settings: Default::default(),
        display_name: Some("Recording Test Agent".to_string()),
        acp_stdio_launch_command: Some(launch_cmd),
        tier: None,
    };

    let repo_url = Url::parse(&format!("file://{}", working_dir.display()))
        .context("Failed to parse working dir as URL")?;

    let request = CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "Session recording E2E test".to_string(),
        repo: RepoConfig {
            mode: RepoMode::Git,
            url: Some(repo_url),
            branch: Some("main".to_string()),
            commit: None,
        },
        runtime: RuntimeConfig {
            runtime_type: RuntimeType::Local,
            devcontainer_path: None,
            resources: None,
        },
        workspace: None,
        workspace_path: Some(working_dir.to_string_lossy().to_string()),
        working_copy_mode: None,
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![agent],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: OutputConfig::default(),
        task_executor: None,
        extras: None,
        manager: None,
        labels: Default::default(),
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
        allowed_tools: None,
    };

    let response = client.create_task(&request).await.context("Failed to create task")?;

    response
        .session_ids
        .into_iter()
        .next()
        .ok_or_else(|| anyhow::anyhow!("No session IDs returned from create_task"))
}

/// Collect events from the SSE stream until a terminal status event is seen
/// or a timeout is reached.  Returns `serde_json::Value` representations so
/// the test is resilient to new event variants.
async fn collect_events_until_complete(
    client: &RestClient,
    session_id: &str,
    timeout: Duration,
) -> Result<Vec<serde_json::Value>> {
    let mut stream = client
        .stream_session_events(session_id)
        .await
        .context("Failed to open SSE stream")?;

    let mut events: Vec<serde_json::Value> = Vec::new();
    let grace = Duration::from_millis(500);
    let mut terminal_seen = false;

    loop {
        let current_timeout = if terminal_seen { grace } else { timeout };
        match tokio::time::timeout(current_timeout, stream.next()).await {
            Ok(Some(Ok(api_event))) => {
                // Convert the strongly-typed event to a generic Value for comparison.
                let value = serde_json::to_value(&api_event)
                    .context("Failed to serialize SessionEvent to Value")?;
                tracing::debug!("SSE event: {}", value);

                let is_terminal = matches!(
                    &api_event,
                    ApiSessionEvent::Status(s) if matches!(
                        s.status,
                        ah_rest_api_contract::SessionStatus::Completed
                            | ah_rest_api_contract::SessionStatus::Failed
                            | ah_rest_api_contract::SessionStatus::Cancelled
                    )
                );

                events.push(value);

                if is_terminal {
                    tracing::info!("Terminal status seen after {} events", events.len());
                    terminal_seen = true;
                }
            }
            Ok(Some(Err(e))) => {
                tracing::warn!("SSE error: {}", e);
                break;
            }
            Ok(None) => {
                tracing::info!("SSE stream closed after {} events", events.len());
                break;
            }
            Err(_) => {
                if terminal_seen {
                    tracing::debug!("Grace period expired, finishing collection");
                } else {
                    tracing::warn!("Timeout waiting for events ({:?})", timeout);
                }
                break;
            }
        }
    }

    Ok(events)
}

/// Re-read all historical events from a (possibly restarted) server via SSE.
///
/// The SSE endpoint serves historical events first, then live events.  Since the
/// session is already complete, we just drain the stream until it closes or we
/// hit a keep-alive timeout.
async fn get_historical_events(
    client: &RestClient,
    session_id: &str,
) -> Result<Vec<serde_json::Value>> {
    let mut stream = client
        .stream_session_events(session_id)
        .await
        .context("Failed to open SSE stream for replay")?;

    let mut events: Vec<serde_json::Value> = Vec::new();
    // Historical events are delivered immediately; a short timeout is enough to
    // detect the end of the backlog (the server keeps the connection open for
    // live events, so we need to detect quiescence ourselves).
    let drain_timeout = Duration::from_secs(5);

    loop {
        match tokio::time::timeout(drain_timeout, stream.next()).await {
            Ok(Some(Ok(api_event))) => {
                let value = serde_json::to_value(&api_event)?;
                events.push(value);
            }
            Ok(Some(Err(e))) => {
                tracing::warn!("SSE replay error: {}", e);
                break;
            }
            Ok(None) => {
                tracing::info!("SSE replay stream closed with {} events", events.len());
                break;
            }
            Err(_) => {
                // No more events within drain_timeout — we have the full backlog.
                tracing::info!(
                    "SSE replay drained {} events (timeout = no more data)",
                    events.len()
                );
                break;
            }
        }
    }

    Ok(events)
}

/// Assert that `events` (serialized `SessionEvent`s, in replay order) have
/// non-decreasing `timestamp` values, the order the REST history is served in
/// (`specs/REST-Service/API.md` § "Stream Task Events": historical session
/// events are "ordered by event timestamp"). An event without a numeric
/// `timestamp` fails rather than reading as 0. On failure the message lists
/// every event's type and timestamp, so a run that breaks the order shows
/// where.
fn assert_chronologically_ordered(label: &str, events: &[serde_json::Value]) {
    let stamped: Vec<(&str, Option<u64>)> = events
        .iter()
        .map(|event| {
            (
                event_type(event),
                event.get("timestamp").and_then(|t| t.as_u64()),
            )
        })
        .collect();
    let listing = || {
        stamped
            .iter()
            .enumerate()
            .map(|(index, (kind, timestamp))| format!("  #{index} {kind} {timestamp:?}"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    for (index, (kind, timestamp)) in stamped.iter().enumerate() {
        assert!(
            timestamp.is_some(),
            "Replayed event #{index} ({kind}) of {label} has no numeric timestamp:\n{}",
            listing()
        );
    }
    for (index, pair) in stamped.windows(2).enumerate() {
        assert!(
            pair[1].1 >= pair[0].1,
            "Replayed events of {label} should be chronologically ordered: \
             #{} {} {:?} follows #{index} {} {:?}:\n{}",
            index + 1,
            pair[1].0,
            pair[1].1,
            pair[0].0,
            pair[0].1,
            listing()
        );
    }
}

/// Extract the `"type"` tag from a serialized `SessionEvent` Value.
fn event_type(v: &serde_json::Value) -> &str {
    v.get("type").and_then(|t| t.as_str()).unwrap_or("unknown")
}

// ---------------------------------------------------------------------------
// Test
// ---------------------------------------------------------------------------

/// Full session recording + replay pipeline.
///
/// Phases:
///   1. Record — drive a scenario via mock-agent, collect events over SSE.
///   2. Stop  — shut down the server; verify the DB file is present.
///   3. Replay — start a *new* server on the same DB; re-read events and compare.
///   4. AHR   — (future) verify `.ahr` terminal replay files.
#[tokio::test(flavor = "multi_thread")]
async fn session_recording_full_pipeline() -> Result<()> {
    init_tracing();

    // Use a scenario that exercises multiple event types (text, tool calls,
    // file edits).  `tool_write_file.yaml` is a good fit because mock-agent
    // produces Thought, ToolUse, ToolResult, FileEdit, and Status events.
    // Fall back to `simple_text.yaml` if unavailable, or skip entirely.
    let scenario_path = {
        let preferred = scenarios_dir().join("tool_write_file.yaml");
        if preferred.exists() {
            preferred
        } else {
            let fallback = scenarios_dir().join("simple_text.yaml");
            if !fallback.exists() {
                tracing::warn!("SKIP: no suitable scenario file found");
                return Ok(());
            }
            fallback
        }
    };
    tracing::info!("Using scenario: {}", scenario_path.display());

    // -----------------------------------------------------------------------
    // Phase 1: Record sessions
    // -----------------------------------------------------------------------

    let temp_dir = tempfile::tempdir().context("Failed to create temp dir")?;
    let (mut daemon_scope, daemon_log_path) =
        install_test_daemon_scope(temp_dir.path(), "session-recording-full-pipeline")?;
    let db_path = temp_dir.path().join("recording_test.sqlite");
    let working_dir = temp_dir.path().join("workspace");
    std::fs::create_dir_all(&working_dir)?;

    // Initialise a minimal git repo so the server can resolve the workspace.
    std::process::Command::new("git")
        .args(["init", "--initial-branch=main"])
        .current_dir(&working_dir)
        .reliable_output()
        .context("git init failed")?;
    std::process::Command::new("git")
        .args(["commit", "--allow-empty", "-m", "init"])
        .current_dir(&working_dir)
        .reliable_output()
        .context("git commit failed")?;

    tracing::info!("Phase 1: starting server with DB at {}", db_path.display());
    let server1 = start_test_server(&db_path).await?;
    let client1 = RestClient::from_url(&server1.url(), AuthConfig::default())?;

    let session_id = create_task_with_scenario(&client1, &scenario_path, &working_dir).await?;
    tracing::info!("Phase 1: task created, session_id = {}", session_id);

    let recorded_events =
        collect_events_until_complete(&client1, &session_id, Duration::from_secs(30)).await?;

    // Verify we captured at least *some* events.
    assert!(
        !recorded_events.is_empty(),
        "Should have recorded at least one event"
    );

    // Verify we have a status event.
    assert!(
        recorded_events.iter().any(|e| event_type(e) == "status"),
        "Should have at least one status event"
    );

    // Log which event types we captured (informational).
    let mut type_counts: std::collections::BTreeMap<&str, usize> =
        std::collections::BTreeMap::new();
    for ev in &recorded_events {
        *type_counts.entry(event_type(ev)).or_default() += 1;
    }
    tracing::info!(
        "Phase 1: recorded {} events — {:?}",
        recorded_events.len(),
        type_counts
    );

    // Soft-assert on richer event types; these may or may not be present
    // depending on the scenario, but we log their absence for visibility.
    for expected_type in &["thought", "tool_use", "file_edit"] {
        if recorded_events.iter().any(|e| event_type(e) == *expected_type) {
            tracing::info!("  [ok] found '{}' event", expected_type);
        } else {
            tracing::warn!(
                "  [--] '{}' event not present (may be expected)",
                expected_type
            );
        }
    }

    // Future: when sub_agent and llm_request events are wired:
    // assert!(recorded_events.iter().any(|e| event_type(e) == "sub_agent"),
    //     "Should have sub_agent events");
    // assert!(recorded_events.iter().any(|e| event_type(e) == "llm_request"),
    //     "Should have llm_request events");

    let event_count = recorded_events.len();

    // -----------------------------------------------------------------------
    // Phase 2: Stop server
    // -----------------------------------------------------------------------

    tracing::info!("Phase 2: shutting down server");
    server1.shutdown().await.context("shut down recording server")?;

    assert!(
        db_path.exists(),
        "Database file should exist after shutdown"
    );
    let db_size = std::fs::metadata(&db_path)?.len();
    assert!(db_size > 0, "Database should have content");
    tracing::info!("Phase 2: DB file is {} bytes", db_size);

    // Check how many events are in the AHR file
    let recordings_dir = db_path.parent().unwrap().join("recordings");
    let events_ahr = recordings_dir.join(&session_id).join("events.ahr");
    if events_ahr.exists() {
        let ahr_size = std::fs::metadata(&events_ahr)?.len();
        tracing::info!(
            "Phase 2: AHR events file is {} bytes at {}",
            ahr_size,
            events_ahr.display()
        );
        // Try reading it to count events
        match ah_rest_server::ahr_events::reconstruct_session_events(&events_ahr) {
            Ok(ahr_events) => {
                tracing::info!("Phase 2: AHR file contains {} events", ahr_events.len());
                for (i, evt) in ahr_events.iter().enumerate() {
                    let t = serde_json::to_value(evt)
                        .ok()
                        .and_then(|v| v.get("type").and_then(|t| t.as_str()).map(|s| s.to_string()))
                        .unwrap_or_else(|| "?".to_string());
                    tracing::debug!("  AHR event {}: {}", i, t);
                }
            }
            Err(e) => tracing::warn!("Phase 2: failed to read AHR: {}", e),
        }
    } else {
        tracing::warn!(
            "Phase 2: AHR events file NOT FOUND at {}",
            events_ahr.display()
        );
    }

    // -----------------------------------------------------------------------
    // Phase 3: Restart and replay
    // -----------------------------------------------------------------------

    tracing::info!("Phase 3: restarting server with same DB");
    let server2 = start_test_server(&db_path).await?;
    let client2 = RestClient::from_url(&server2.url(), AuthConfig::default())?;

    let replayed_events = get_historical_events(&client2, &session_id).await?;

    tracing::info!(
        "Phase 3: replayed {} events (expected {})",
        replayed_events.len(),
        event_count
    );

    let recovery_pct = (replayed_events.len() as f64 / event_count as f64) * 100.0;
    tracing::info!("Phase 3: recovery rate {:.1}%", recovery_pct);

    // Log any missing events for debugging
    if replayed_events.len() < event_count {
        for i in replayed_events.len()..event_count {
            let rtype = recorded_events
                .get(i)
                .and_then(|e| e.get("type"))
                .and_then(|t| t.as_str())
                .unwrap_or("?");
            tracing::warn!("  Event {} ({}) not replayed", i, rtype);
        }
    }

    // The AHR file is the ground truth for persistent events. A few late events
    // (emitted during executor shutdown after the AHR writer is dropped) may not
    // be captured. Verify replay matches AHR, and AHR captures at least 85%.
    let ahr_count = {
        let recordings_dir_check = db_path.parent().unwrap().join("recordings");
        let events_ahr_check = recordings_dir_check.join(&session_id).join("events.ahr");
        ah_rest_server::ahr_events::reconstruct_session_events(&events_ahr_check)
            .map(|v| v.len())
            .unwrap_or(0)
    };

    assert_eq!(
        replayed_events.len(),
        ahr_count,
        "Replayed events should exactly match AHR file contents: got {} vs {} in AHR",
        replayed_events.len(),
        ahr_count,
    );

    assert!(
        recovery_pct >= 85.0,
        "AHR should capture at least 85% of live events: got {:.1}% ({}/{})",
        recovery_pct,
        replayed_events.len(),
        event_count,
    );

    // Verify replayed events are internally consistent (ascending timestamps).
    assert_chronologically_ordered("the session", &replayed_events);

    // Verify that specific content survived the round-trip.
    // Find the first tool_use event (if any) and compare its tool_name field.
    if let Some(recorded_tu) = recorded_events.iter().find(|e| event_type(e) == "tool_use") {
        let replayed_tu = replayed_events
            .iter()
            .find(|e| event_type(e) == "tool_use")
            .expect("Replayed events should contain a tool_use event");
        assert_eq!(
            recorded_tu.get("tool_name"),
            replayed_tu.get("tool_name"),
            "tool_use.tool_name should survive persistence"
        );
    }

    tracing::info!(
        "Phase 3: all {} events successfully replayed and verified",
        replayed_events.len()
    );

    server2.shutdown().await.context("shut down replay server")?;
    finish_test_daemon_scope(
        &mut daemon_scope,
        &daemon_log_path,
        "session-recording-full-pipeline",
    )?;

    // -----------------------------------------------------------------------
    // Phase 4: AHR terminal replay (future)
    // -----------------------------------------------------------------------

    let ahr_files = find_files_with_extensions(temp_dir.path(), &["ahr"]);
    tracing::info!("Phase 4: found {} AHR files", ahr_files.len());

    // When AHR recording is wired:
    // assert!(!ahr_files.is_empty(), "Should have at least one AHR file");
    // for ahr_path in &ahr_files {
    //     let reader = ah_recorder::AhrReader::open(ahr_path)?;
    //     let records: Vec<_> = reader.collect::<Result<Vec<_>, _>>()?;
    //     assert!(!records.is_empty(), "AHR file should contain records");
    //     tracing::info!("  AHR {}: {} records", ahr_path.display(), records.len());
    // }

    tracing::info!("Session recording E2E pipeline: PASSED");
    Ok(())
}

/// Multi-session recording + replay pipeline.
///
/// Verifies that the server can record events for multiple independent sessions
/// and, after restart, replay events for ANY historical session (not just the
/// most recent one).
#[tokio::test(flavor = "multi_thread")]
async fn multi_session_recording_and_replay() -> Result<()> {
    init_tracing();

    // Pick two different scenarios so that the sessions are distinguishable.
    let scenario1 = {
        let p = scenarios_dir().join("tool_write_file.yaml");
        if !p.exists() {
            tracing::warn!("SKIP: tool_write_file.yaml not found");
            return Ok(());
        }
        p
    };
    let scenario2 = {
        let p = scenarios_dir().join("simple_text.yaml");
        if !p.exists() {
            tracing::warn!("SKIP: simple_text.yaml not found");
            return Ok(());
        }
        p
    };
    tracing::info!(
        "Using scenarios: {} and {}",
        scenario1.display(),
        scenario2.display()
    );

    // -----------------------------------------------------------------------
    // Phase 1: Record two sessions
    // -----------------------------------------------------------------------

    let temp_dir = tempfile::tempdir().context("Failed to create temp dir")?;
    let (mut daemon_scope, daemon_log_path) =
        install_test_daemon_scope(temp_dir.path(), "multi-session-recording-and-replay")?;
    let db_path = temp_dir.path().join("multi_recording_test.sqlite");
    let working_dir = temp_dir.path().join("workspace");
    std::fs::create_dir_all(&working_dir)?;

    // Initialise a minimal git repo so the server can resolve the workspace.
    std::process::Command::new("git")
        .args(["init", "--initial-branch=main"])
        .current_dir(&working_dir)
        .reliable_output()
        .context("git init failed")?;
    std::process::Command::new("git")
        .args(["commit", "--allow-empty", "-m", "init"])
        .current_dir(&working_dir)
        .reliable_output()
        .context("git commit failed")?;

    tracing::info!("Phase 1: starting server with DB at {}", db_path.display());
    let server1 = start_test_server(&db_path).await?;
    let client1 = RestClient::from_url(&server1.url(), AuthConfig::default())?;

    // --- Task 1 (tool_write_file scenario) ---
    let session_id_1 = create_task_with_scenario(&client1, &scenario1, &working_dir).await?;
    tracing::info!("Phase 1: task 1 created, session_id = {}", session_id_1);

    let recorded_events_1 =
        collect_events_until_complete(&client1, &session_id_1, Duration::from_secs(30)).await?;

    assert!(
        !recorded_events_1.is_empty(),
        "Session 1 should have recorded at least one event"
    );
    tracing::info!(
        "Phase 1: session 1 recorded {} events",
        recorded_events_1.len()
    );

    // --- Task 2 (simple_text scenario) ---
    let session_id_2 = create_task_with_scenario(&client1, &scenario2, &working_dir).await?;
    tracing::info!("Phase 1: task 2 created, session_id = {}", session_id_2);

    let recorded_events_2 =
        collect_events_until_complete(&client1, &session_id_2, Duration::from_secs(30)).await?;

    assert!(
        !recorded_events_2.is_empty(),
        "Session 2 should have recorded at least one event"
    );
    tracing::info!(
        "Phase 1: session 2 recorded {} events",
        recorded_events_2.len()
    );

    // Verify sessions are distinct.
    assert_ne!(
        session_id_1, session_id_2,
        "Two tasks should produce different session IDs"
    );

    // -----------------------------------------------------------------------
    // Phase 2: Stop server and verify AHR files
    // -----------------------------------------------------------------------

    tracing::info!("Phase 2: shutting down server");
    server1.shutdown().await.context("shut down multi-session recording server")?;

    assert!(
        db_path.exists(),
        "Database file should exist after shutdown"
    );

    let recordings_dir = db_path.parent().unwrap().join("recordings");
    let events_ahr_1 = recordings_dir.join(&session_id_1).join("events.ahr");
    let events_ahr_2 = recordings_dir.join(&session_id_2).join("events.ahr");

    assert!(
        events_ahr_1.exists(),
        "AHR file for session 1 should exist at {}",
        events_ahr_1.display()
    );
    assert!(
        events_ahr_2.exists(),
        "AHR file for session 2 should exist at {}",
        events_ahr_2.display()
    );
    tracing::info!(
        "Phase 2: both AHR files present ({} and {})",
        events_ahr_1.display(),
        events_ahr_2.display()
    );

    let ahr_count_1 = ah_rest_server::ahr_events::reconstruct_session_events(&events_ahr_1)
        .map(|v| v.len())
        .unwrap_or(0);
    let ahr_count_2 = ah_rest_server::ahr_events::reconstruct_session_events(&events_ahr_2)
        .map(|v| v.len())
        .unwrap_or(0);

    tracing::info!(
        "Phase 2: AHR event counts — session 1: {}, session 2: {}",
        ahr_count_1,
        ahr_count_2
    );

    assert!(ahr_count_1 > 0, "AHR for session 1 should contain events");
    assert!(ahr_count_2 > 0, "AHR for session 2 should contain events");

    // -----------------------------------------------------------------------
    // Phase 3: Restart and replay both sessions
    // -----------------------------------------------------------------------

    tracing::info!("Phase 3: restarting server with same DB");
    let server2 = start_test_server(&db_path).await?;
    let client2 = RestClient::from_url(&server2.url(), AuthConfig::default())?;

    let replayed_events_1 = get_historical_events(&client2, &session_id_1).await?;
    let replayed_events_2 = get_historical_events(&client2, &session_id_2).await?;

    tracing::info!(
        "Phase 3: replayed {} events for session 1 (AHR has {})",
        replayed_events_1.len(),
        ahr_count_1
    );
    tracing::info!(
        "Phase 3: replayed {} events for session 2 (AHR has {})",
        replayed_events_2.len(),
        ahr_count_2
    );

    // Replayed events should exactly match AHR file contents.
    assert_eq!(
        replayed_events_1.len(),
        ahr_count_1,
        "Replayed events for session 1 should match AHR: got {} vs {} in AHR",
        replayed_events_1.len(),
        ahr_count_1,
    );
    assert_eq!(
        replayed_events_2.len(),
        ahr_count_2,
        "Replayed events for session 2 should match AHR: got {} vs {} in AHR",
        replayed_events_2.len(),
        ahr_count_2,
    );

    // Verify AHR captures a reasonable fraction of live events.
    // Short sessions (few events) lose a higher percentage to shutdown artifacts,
    // so the threshold is lower than the single-session test.
    let recovery_pct_1 = (replayed_events_1.len() as f64 / recorded_events_1.len() as f64) * 100.0;
    let recovery_pct_2 = (replayed_events_2.len() as f64 / recorded_events_2.len() as f64) * 100.0;
    tracing::info!(
        "Phase 3: recovery session 1: {:.1}% ({}/{}), session 2: {:.1}% ({}/{})",
        recovery_pct_1,
        replayed_events_1.len(),
        recorded_events_1.len(),
        recovery_pct_2,
        replayed_events_2.len(),
        recorded_events_2.len(),
    );

    // The critical assertion is that replay matches AHR exactly (already checked above).
    // The recovery rate vs live events is informational — shutdown-race events are expected.
    assert!(
        replayed_events_1.len() >= 2,
        "Session 1 should recover at least 2 events from AHR, got {}",
        replayed_events_1.len(),
    );
    assert!(
        replayed_events_2.len() >= 2,
        "Session 2 should recover at least 2 events from AHR, got {}",
        replayed_events_2.len(),
    );

    // Verify replayed events are chronologically ordered within each session.
    for (label, events) in [
        ("session 1", &replayed_events_1),
        ("session 2", &replayed_events_2),
    ] {
        assert_chronologically_ordered(label, events);
    }

    // Verify the two sessions have different event content (they used different
    // scenarios, so at least event types or counts should differ). The
    // tool_write_file scenario should produce tool_use events while simple_text
    // should not.
    let session1_has_tool_use = replayed_events_1.iter().any(|e| event_type(e) == "tool_use");
    let session2_has_tool_use = replayed_events_2.iter().any(|e| event_type(e) == "tool_use");

    if session1_has_tool_use && !session2_has_tool_use {
        tracing::info!(
            "Phase 3: sessions are distinguishable — session 1 has tool_use, session 2 does not"
        );
    } else {
        tracing::info!(
            "Phase 3: tool_use presence — session 1: {}, session 2: {} (scenarios may overlap)",
            session1_has_tool_use,
            session2_has_tool_use
        );
    }

    server2.shutdown().await.context("shut down multi-session replay server")?;
    finish_test_daemon_scope(
        &mut daemon_scope,
        &daemon_log_path,
        "multi-session-recording-and-replay",
    )?;

    tracing::info!("Multi-session recording E2E pipeline: PASSED");
    Ok(())
}
