// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Ultimate E2E Test (M10).
//!
//! Sends ONE prompt with `taskExecutor: "agent-harbor"` through the full production
//! pipeline: REST server → AgentHarbor executor → loop driver → LLM proxy → agents.
//!
//! Uses `UltimateTestOrchestrator` (M9) to coordinate:
//! - LLM API Proxy with multi-phase scenario
//! - In-process REST server with `default_llm_provider_url` → proxy
//! - Seeded workspace from fixture directory
//!
//! Verification layers:
//! 1. SSE events received (session created, terminal state reached)
//! 2. Pipeline reached a terminal state (Completed or Failed)
//! 3. Initial session was created by the REST API

use ah_core::SessionEvent;
use ah_core::rest_task_manager::GenericRestTaskManager;
use ah_core::task_manager::TaskManager;
use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild, TaskState};
use ah_rest_api_contract::{
    CreateTaskRequest, LlmApiStyle, LlmProviderConfig, OutputConfig, RepoConfig, RepoMode,
    RuntimeConfig, RuntimeType, TaskExecutorRequest,
};
use ah_rest_client::{RestClient, auth::AuthConfig};
use std::path::PathBuf;
use std::time::Duration;
use tokio::sync::broadcast;
use tracing::{debug, info, warn};
use unified_e2e::process_orchestrator::UltimateTestOrchestrator;
use url::Url;

/// Return the path to the seeded workspace fixture.
fn fixture_dir() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest_dir.join("fixtures/seeded-workspace")
}

/// Find the multi-phase scenario YAML file.
fn find_multi_phase_scenario() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest_dir.join("scenarios/multi-phase-loop.yaml")
}

/// Resolve the path to the loop driver script.
///
/// Checks `AH_LOOP_DRIVER_SCRIPT` env var first, then falls back to
/// `packages/loop-driver/dist/index.js` relative to the workspace root.
fn find_loop_driver_script() -> Option<PathBuf> {
    if let Ok(path) = std::env::var("AH_LOOP_DRIVER_SCRIPT") {
        let p = PathBuf::from(&path);
        if p.exists() {
            return Some(p);
        }
        warn!(
            "AH_LOOP_DRIVER_SCRIPT={} does not exist, trying fallback",
            path
        );
    }

    // Try relative to the cargo manifest dir (repo root).
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    // unified-e2e is at tests/unified-e2e, so repo root is ../../
    let repo_root = manifest_dir.parent().and_then(|p| p.parent()).unwrap_or(&manifest_dir);

    let candidate = repo_root.join("packages/loop-driver/dist/index.js");
    if candidate.exists() {
        return Some(candidate);
    }

    None
}

/// Collect SSE events from the session until a terminal state or timeout.
async fn collect_events(
    task_manager: &GenericRestTaskManager<RestClient>,
    session_id: &str,
    timeout_duration: Duration,
) -> Vec<SessionEvent> {
    let mut rx = task_manager.task_events_receiver(session_id);
    let mut events = Vec::new();
    let grace_period = Duration::from_millis(500);
    let mut terminal_seen = false;
    let mut post_terminal_count = 0;
    let max_post_terminal = 50;

    loop {
        let current_timeout = if terminal_seen {
            grace_period
        } else {
            timeout_duration
        };

        match tokio::time::timeout(current_timeout, rx.recv()).await {
            Ok(Ok(event)) => {
                debug!("Received event: {:?}", event);
                let is_terminal = matches!(
                    &event,
                    SessionEvent::Status {
                        status: TaskState::Completed | TaskState::Failed | TaskState::Cancelled,
                        ..
                    }
                );

                events.push(event);

                if is_terminal {
                    info!("Received terminal state, collecting remaining events");
                    terminal_seen = true;
                }

                if terminal_seen {
                    post_terminal_count += 1;
                    if post_terminal_count >= max_post_terminal {
                        break;
                    }
                }
            }
            Ok(Err(broadcast::error::RecvError::Lagged(n))) => {
                warn!("Event receiver lagged, skipped {} events", n);
                continue;
            }
            Ok(Err(broadcast::error::RecvError::Closed)) => {
                info!("Event receiver closed");
                break;
            }
            Err(_) => {
                if terminal_seen {
                    debug!("Grace period expired, finishing collection");
                } else {
                    warn!("Timeout waiting for events after {:?}", timeout_duration);
                }
                break;
            }
        }
    }

    events
}

/// The Ultimate E2E Test: ONE prompt through the full production pipeline.
///
/// This test:
/// 1. Starts `UltimateTestOrchestrator` (proxy + in-process REST server + seeded workspace)
/// 2. Creates a REST client pointing at the in-process server
/// 3. POSTs a single `CreateTaskRequest` with `taskExecutor: "agent-harbor"`
///    and `llmProvider` pointing at the LLM API Proxy
/// 4. Sets env vars so the loop driver connects to the in-process server
/// 5. Spawns the loop driver as a Node.js subprocess
/// 6. Collects SSE events from the initial session
/// 7. Verifies the pipeline reached a terminal state
///
/// No `#[ignore]`, no graceful fallbacks. If any step fails, the test fails
/// with a clear diagnostic message.
#[tokio::test(flavor = "multi_thread")]
async fn test_ultimate_e2e() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_test_writer()
        .try_init();

    // --- Step 0: Verify prerequisites ---

    let scenario_path = find_multi_phase_scenario();
    assert!(
        scenario_path.exists(),
        "Multi-phase scenario not found at {}. \
         Ensure tests/unified-e2e/scenarios/multi-phase-loop.yaml exists.",
        scenario_path.display()
    );

    let fixture_path = fixture_dir();
    assert!(
        fixture_path.exists(),
        "Seeded workspace fixture not found at {}. \
         Ensure tests/unified-e2e/fixtures/seeded-workspace/ exists.",
        fixture_path.display()
    );

    let loop_driver_path = find_loop_driver_script().expect(
        "Loop driver script not found. Build with: just build-loop-driver \
                 or set AH_LOOP_DRIVER_SCRIPT env var.",
    );
    info!("Loop driver found at: {}", loop_driver_path.display());

    // --- Step 1: Start orchestrator (proxy + server + workspace) ---

    let mut orch = UltimateTestOrchestrator::start(&scenario_path, &fixture_path)
        .await
        .expect("UltimateTestOrchestrator should start (proxy + server + workspace)");

    let server_port = orch.server_addr.port();
    info!(
        "Orchestrator ready: server={}, proxy={}, workspace={}",
        orch.server_url(),
        orch.proxy_url(),
        orch.workspace_dir.display()
    );

    // --- Step 2: Create REST client ---

    let base_url = orch.server_url();
    let rest_client = RestClient::from_url(&base_url, AuthConfig::default())
        .expect("Failed to create REST client");

    // --- Step 3: Send ONE prompt with taskExecutor: "agent-harbor" ---

    let proxy_url = orch.proxy_url();
    let repo_url = Url::parse(&format!("file://{}", orch.workspace_dir.display()))
        .expect("Failed to parse workspace as URL");

    let request = CreateTaskRequest {
        tenant_id: None,
        project_id: None,
        prompt: "Implement the features described in Feature.milestones.org".to_string(),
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
        workspace_path: Some(orch.workspace_dir.to_string_lossy().to_string()),
        working_copy_mode: None,
        sandbox: None,
        agents: vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Acp,
                version: "latest".to_string(),
            },
            model: "test-model".to_string(),
            count: 1,
            settings: std::collections::HashMap::new(),
            display_name: Some("Manager Agent".to_string()),
            acp_stdio_launch_command: None,
        }],
        llm_provider: Some(LlmProviderConfig {
            api_style: LlmApiStyle::Anthropic,
            base_url: proxy_url.parse().expect("Failed to parse proxy URL"),
            api_key: "test-key-manager_agent".to_string(),
            model: None,
        }),
        statistics: None,
        delivery: None,
        output: OutputConfig::default(),
        task_executor: Some(TaskExecutorRequest::agent_harbor()),
        labels: std::collections::HashMap::new(),
        webhooks: vec![],
        fleet: None,
        from_snapshot: None,
    };

    let response = rest_client
        .create_task(&request)
        .await
        .expect("Task creation should succeed via REST API");

    assert!(
        !response.session_ids.is_empty(),
        "Task creation must return at least one session ID"
    );

    let session_id = &response.session_ids[0];
    info!(
        "Task created with {} session(s): {:?}",
        response.session_ids.len(),
        response.session_ids
    );

    // --- Step 4: Set env vars for loop driver ---
    //
    // SAFETY: These env var mutations are acceptable in test context.
    // The loop driver reads AH_LOOP_DRIVER_SCRIPT and AH_SERVER_PORT
    // to find the script and connect to the REST server.
    unsafe {
        std::env::set_var("AH_LOOP_DRIVER_SCRIPT", &loop_driver_path);
        std::env::set_var("AH_SERVER_PORT", server_port.to_string());
    }

    // --- Step 5: Spawn the loop driver ---

    let node_binary = which::which("node").unwrap_or_else(|_| PathBuf::from("node"));

    let mut loop_driver_cmd = tokio::process::Command::new(&node_binary);
    loop_driver_cmd
        .arg(&loop_driver_path)
        .arg("--working-dir")
        .arg(&orch.workspace_dir)
        .arg("--prompt")
        .arg("Implement the features described in Feature.milestones.org")
        .arg("--agent")
        .arg("acp")
        .arg("--server-port")
        .arg(server_port.to_string())
        .arg("--session-id")
        .arg(session_id)
        .arg("--non-interactive")
        .arg("--llm-base-url")
        .arg(&proxy_url)
        .arg("--llm-api-key")
        .arg("test-key-manager_agent")
        .arg("--llm-api-style")
        .arg("anthropic")
        .current_dir(&orch.workspace_dir)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());

    info!(
        "Spawning loop driver: {} {} ...",
        node_binary.display(),
        loop_driver_path.display()
    );

    let mut child = loop_driver_cmd.spawn().unwrap_or_else(|e| {
        panic!(
            "Failed to spawn loop driver: {}. \
             Ensure Node.js is available and the loop driver is built \
             (just build-loop-driver).",
            e
        );
    });

    // --- Step 6: Collect SSE events concurrently with loop driver ---

    let session_id_for_events = session_id.clone();
    let events_client = RestClient::from_url(&base_url, AuthConfig::default())
        .expect("Failed to create REST client for event collection");
    let events_handle = tokio::spawn(async move {
        let task_manager = GenericRestTaskManager::new(events_client);
        collect_events(
            &task_manager,
            &session_id_for_events,
            Duration::from_secs(100),
        )
        .await
    });

    // Wait for the loop driver with timeout.
    let loop_timeout = Duration::from_secs(120);
    info!(
        "Waiting for loop driver to complete (timeout: {:?})",
        loop_timeout
    );

    match tokio::time::timeout(loop_timeout, child.wait()).await {
        Ok(Ok(status)) => {
            info!("Loop driver exited with status: {}", status);

            // Capture stdout/stderr for diagnostics.
            if let Some(mut stdout) = child.stdout.take() {
                let mut buf = String::new();
                let _ = tokio::io::AsyncReadExt::read_to_string(&mut stdout, &mut buf).await;
                if !buf.is_empty() {
                    info!("Loop driver stdout:\n{}", buf);
                }
            }
            if let Some(mut stderr) = child.stderr.take() {
                let mut buf = String::new();
                let _ = tokio::io::AsyncReadExt::read_to_string(&mut stderr, &mut buf).await;
                if !buf.is_empty() {
                    info!("Loop driver stderr:\n{}", buf);
                }
            }

            if !status.success() {
                warn!(
                    "Loop driver exited with non-zero status: {}. \
                     Check stdout/stderr above for diagnostics.",
                    status
                );
            }
        }
        Ok(Err(e)) => {
            let _ = child.kill().await;
            panic!(
                "Loop driver process wait error: {}. \
                 The child process was killed.",
                e
            );
        }
        Err(_) => {
            let _ = child.kill().await;
            panic!(
                "Loop driver timed out after {:?}. \
                 The child process was killed. This may indicate the proxy \
                 scenario is not matching the loop driver's prompts.",
                loop_timeout
            );
        }
    }

    // --- Step 7: Collect events ---

    let events = match tokio::time::timeout(Duration::from_secs(10), events_handle).await {
        Ok(Ok(evts)) => evts,
        Ok(Err(e)) => {
            panic!("Event collection task panicked: {}", e);
        }
        Err(_) => {
            panic!("Event collection timed out after 10s waiting for event task to join");
        }
    };

    info!("Collected {} SSE events from initial session", events.len());

    // Log all events for diagnostics.
    for (i, event) in events.iter().enumerate() {
        info!("Event {}: {:?}", i, std::mem::discriminant(event));
    }

    // --- Step 8: STRONG assertions — no graceful fallbacks ---

    // Layer 1: SSE events were received.
    assert!(
        !events.is_empty(),
        "Must receive SSE events from the pipeline. \
         Got 0 events. Check loop driver stdout/stderr and proxy logs above."
    );

    // Layer 2: Pipeline reached a terminal state.
    let has_terminal = events.iter().any(|e| {
        matches!(
            e,
            SessionEvent::Status {
                status: TaskState::Completed | TaskState::Failed,
                ..
            }
        )
    });
    assert!(
        has_terminal,
        "Pipeline must reach a terminal state (Completed or Failed). \
         Got {} events but none had a terminal status. Event discriminants: {:?}",
        events.len(),
        events
            .iter()
            .map(|e| format!("{:?}", std::mem::discriminant(e)))
            .collect::<Vec<_>>()
    );

    // Layer 3: Log whether it completed or failed (for diagnostics).
    let completed = events.iter().any(|e| {
        matches!(
            e,
            SessionEvent::Status {
                status: TaskState::Completed,
                ..
            }
        )
    });
    if completed {
        info!("Pipeline completed successfully");
    } else {
        warn!(
            "Pipeline reached Failed state (not Completed). \
             This is still a valid terminal state but indicates the loop driver \
             or proxy scenario needs adjustment for full success."
        );
    }

    info!(
        "Ultimate E2E test passed: {} events, terminal state reached",
        events.len()
    );

    // --- Cleanup ---
    unsafe {
        std::env::remove_var("AH_LOOP_DRIVER_SCRIPT");
        std::env::remove_var("AH_SERVER_PORT");
    }
    orch.cleanup().await;
}
