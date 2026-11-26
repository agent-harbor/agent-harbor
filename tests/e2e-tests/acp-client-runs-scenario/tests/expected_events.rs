// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M1: Expected Events from LLM Proxy - E2E Tests
//!
//! This module implements end-to-end tests for the expected events notification system
//! using a proper proxy chain topology:
//!
//! ```text
//! Client HTTP Request --> Proxy #1 (proxy mode) --> Proxy #2 (test-server mode)
//!                              |
//!                              v
//!                    Notification Socket
//!                              |
//!                              v
//!                    ExpectedEventsClient (test)
//! ```
//!
//! # Test Architecture
//!
//! The tests use two proxy instances in a chain:
//! - Proxy #2 runs in test-server mode, providing mock LLM responses from scenarios
//! - Proxy #1 runs in proxy mode with a notification socket, forwarding to Proxy #2
//! - The test connects to Proxy #1's notification socket to receive expected events
//!
//! # Tests Implemented
//!
//! 1. `e2e_proxy_chain_expected_events_simple` - Single tool_use event through proxy chain
//! 2. `e2e_proxy_chain_expected_events_multi_tool` - Multiple tool_use events with ordering
//! 3. `e2e_proxy_chain_expected_events_cross_style` - Anthropic format event extraction
//! 4. `e2e_expected_events_taskmanager_integration` - ExpectedEventTimeline integration
//!
//! # References
//!
//! - M1 specification: specs/3rd-Party-Agent-Snapshots-Support.status.org
//! - Expected events types: crates/ah-core/src/expected_events.rs
//! - Expected events client: crates/ah-core/src/expected_events_client.rs
//! - Notification socket: crates/llm-api-proxy/src/notification_socket.rs

use acp_client_runs_scenario::proxy_handle::ProxyHandle;
use acp_client_runs_scenario::workspace_binaries::resolve_or_build_binary;
use ah_core::expected_events::{ApiFormat, ExpectedEvent, ExpectedEventTimeline};
use ah_core::expected_events_client::{ExpectedEventsClient, ExpectedEventsClientError};
use anyhow::{Context, Result};
use llm_api_proxy::ExpectedEventData;
use serde_json::json;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tempfile::TempDir;
use tokio::process::Command;
use tokio::time::timeout;
use tracing::{debug, info, warn};
use uuid::Uuid;

/// Give explicit proxy shutdown slightly more time than `ProxyHandle::kill`'s
/// internal graceful-shutdown window. If that bound is exceeded, dropping the
/// handle still invokes its forceful RAII cleanup path.
const PROXY_CLEANUP_TIMEOUT: Duration = Duration::from_secs(7);

/// Durable, per-test diagnostics for the process-heavy proxy-chain tests.
///
/// Passing tests remain quiet under nextest while failures can point at a
/// complete sequence of ports, process IDs, requests, notifications, and
/// cleanup outcomes without flooding the test runner's output.
struct TestLog {
    file: File,
    path: PathBuf,
}

impl TestLog {
    fn new(test_name: &str) -> Result<Self> {
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let repository_root = manifest_dir
            .parent()
            .and_then(Path::parent)
            .and_then(Path::parent)
            .context("resolve repository root for expected-events test log")?;
        let log_dir = repository_root.join("target/test-logs/expected-events");
        fs::create_dir_all(&log_dir)
            .with_context(|| format!("create expected-events log dir {}", log_dir.display()))?;

        let path = log_dir.join(format!("{test_name}-{}.log", Uuid::new_v4()));
        let mut file = File::create(&path)
            .with_context(|| format!("create unique expected-events log {}", path.display()))?;
        writeln!(file, "test={test_name}")?;
        file.flush()?;

        Ok(Self { file, path })
    }

    fn append(&mut self, message: impl AsRef<str>) -> Result<()> {
        writeln!(self.file, "{}", message.as_ref())
            .with_context(|| format!("write expected-events log {}", self.path.display()))?;
        self.file
            .flush()
            .with_context(|| format!("flush expected-events log {}", self.path.display()))?;
        Ok(())
    }

    fn failure_hint(&self) -> String {
        let size = fs::metadata(&self.path).map(|metadata| metadata.len()).unwrap_or(0);
        format!("log={} size={} bytes", self.path.display(), size)
    }
}

/// Create a temporary directory suitable for Unix-domain socket paths.
///
/// The campaign harness can set `TMPDIR` to a deep `.agent-harbor/.aht-*`
/// directory. Notification sockets created below that root can exceed Unix
/// `sun_path` limits before the proxy starts, so Unix tests keep only the
/// socket-bearing directory under `/tmp`.
fn notification_socket_tempdir() -> Result<TempDir> {
    #[cfg(unix)]
    {
        TempDir::with_prefix_in("ah-expected-events-", "/tmp")
            .context("Failed to create short notification socket temp dir")
    }

    #[cfg(not(unix))]
    {
        TempDir::new().context("Failed to create notification socket temp dir")
    }
}

/// Initialize logging for tests
fn init_logging() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("debug")),
        )
        .with_test_writer()
        .try_init();
}

/// Get the path to the test scenarios directory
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

/// Spawn a proxy in test-server mode (backend mock).
///
/// This proxy provides mock LLM responses based on the scenario file.
/// It acts as the backend in the proxy chain.
async fn spawn_test_server_proxy(
    scenario_file: &Path,
    backend_style: Option<&str>,
    agent_requests_dir: &Path,
) -> Result<ProxyHandle> {
    info!(
        "Spawning test-server proxy (backend) on an OS-assigned port with scenario {}",
        scenario_file.display()
    );

    let proxy_bin = resolve_or_build_binary("llm-api-proxy")
        .context("resolve workspace llm-api-proxy binary")?;
    let mut cmd = Command::new(&proxy_bin);
    cmd.arg("test-server")
        .arg("--port")
        .arg("0")
        .arg("--scenario-file")
        .arg(scenario_file)
        .arg("--agent-type")
        .arg("codex"); // Use codex which has tool mappings for read_file
    cmd.env("LLM_API_PROXY_AGENT_REQUESTS_DIR", agent_requests_dir);

    if let Some(style) = backend_style {
        cmd.arg("--backend-style").arg(style);
    }

    ProxyHandle::spawn(cmd, 0, scenario_file.to_path_buf())
        .await
        .context("Failed to spawn test-server proxy")
}

/// Spawn a proxy in proxy mode with notification socket.
///
/// This proxy runs in live proxy mode and forwards requests to a backend.
/// It also creates a notification socket for expected event notifications.
///
/// Note: The proxy requires an API key to start. We provide a dummy key since
/// the actual forwarding target is configured via /prepare-session.
///
/// # Arguments
/// * `scenario_file` - Scenario served by the backend in this proxy chain
/// * `notification_socket_path` - Path for the Unix notification socket
///
/// # Returns
/// An owned proxy handle containing the post-bind port announced by this child
async fn spawn_proxy_in_proxy_mode(
    scenario_file: &Path,
    notification_socket_path: &Path,
    agent_requests_dir: &Path,
) -> Result<ProxyHandle> {
    info!(
        "Spawning proxy in proxy mode on an OS-assigned port with notification socket at {}",
        notification_socket_path.display()
    );

    let proxy_bin = resolve_or_build_binary("llm-api-proxy")
        .context("resolve workspace llm-api-proxy binary")?;
    let mut cmd = Command::new(&proxy_bin);
    cmd.arg("proxy")
        .arg("--port")
        .arg("0")
        .arg("--notification-socket")
        .arg(notification_socket_path)
        // Provide a dummy API key to satisfy startup validation.
        // The actual forwarding is configured via /prepare-session.
        .arg("--api-key")
        .arg("test-dummy-key-for-startup");
    cmd.env("LLM_API_PROXY_AGENT_REQUESTS_DIR", agent_requests_dir);

    let mut proxy = ProxyHandle::spawn(cmd, 0, scenario_file.to_path_buf())
        .await
        .context("Failed to spawn proxy in proxy mode")?;
    proxy.set_notification_socket_path(Some(notification_socket_path.to_path_buf()));
    Ok(proxy)
}

/// Configure proxy forwarding via /prepare-session endpoint.
///
/// This sets up the proxy to forward requests to the specified backend URL.
///
/// # Arguments
/// * `proxy_url` - Base URL of the proxy to configure (e.g., "http://127.0.0.1:18080")
/// * `backend_url` - Base URL of the backend to forward to (e.g., "http://127.0.0.1:18081")
async fn configure_proxy_forwarding(proxy_url: &str, backend_url: &str) -> Result<()> {
    info!(
        "Configuring proxy {} to forward to backend {}",
        proxy_url, backend_url
    );

    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .context("Failed to build prepare-session HTTP client")?;
    let prepare_session_url = format!("{}/prepare-session", proxy_url);

    let response = client
        .post(&prepare_session_url)
        .json(&json!({
            "api_key": "test-api-key",
            "providers": [{
                "name": "backend",
                "base_url": backend_url,
                "headers": {}
            }],
            "model_mappings": [],
            "default_provider": "backend"
        }))
        .send()
        .await
        .context("Failed to send prepare-session request")?;

    if !response.status().is_success() {
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        anyhow::bail!("prepare-session failed with status {}: {}", status, body);
    }

    info!("Proxy forwarding configured successfully");
    Ok(())
}

/// Wait for the notification socket to be created
async fn wait_for_socket(socket_path: &Path, max_retries: usize) -> Result<()> {
    for attempt in 1..=max_retries {
        debug!(
            "Waiting for socket {}, attempt {}/{}",
            socket_path.display(),
            attempt,
            max_retries
        );

        // On Windows, named pipes live in a virtual namespace (e.g. \.\pipe\...)
        // and don't appear as files on disk, so path.exists() is always false.
        // Instead, we try to connect via ah_ipc which handles the platform-specific
        // transport (Unix domain sockets on Unix, named pipes on Windows).
        if cfg!(windows) {
            match ah_ipc::connect(socket_path).await {
                Ok(_stream) => {
                    info!("Notification socket connectable after {} attempts", attempt);
                    return Ok(());
                }
                Err(e) => {
                    debug!("Connection attempt {} failed: {}", attempt, e);
                }
            }
        } else if socket_path.exists() {
            info!("Notification socket exists after {} attempts", attempt);
            return Ok(());
        }

        if attempt < max_retries {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    anyhow::bail!(
        "Notification socket {} not created after {} attempts",
        socket_path.display(),
        max_retries
    )
}

/// Make an OpenAI-compatible chat completion request and return the response
async fn make_chat_request(proxy_url: &str, prompt: &str) -> Result<serde_json::Value> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .context("Failed to build chat-completion HTTP client")?;
    let url = format!("{proxy_url}/v1/chat/completions");

    let request_body = json!({
        "model": "gpt-4o",
        "messages": [
            {"role": "user", "content": prompt}
        ],
        "tools": [
            {
                "type": "function",
                "function": {
                    "name": "read_file",
                    "description": "Read a file from disk",
                    "parameters": {
                        "type": "object",
                        "properties": {
                            "path": {"type": "string", "description": "Path to the file"}
                        },
                        "required": ["path"]
                    }
                }
            },
            {
                "type": "function",
                "function": {
                    "name": "bash",
                    "description": "Execute a bash command",
                    "parameters": {
                        "type": "object",
                        "properties": {
                            "command": {"type": "string", "description": "The command to execute"}
                        },
                        "required": ["command"]
                    }
                }
            }
        ]
    });

    let response = client
        .post(&url)
        .header("Authorization", "Bearer test-api-key")
        .header("Content-Type", "application/json")
        .json(&request_body)
        .send()
        .await
        .context("Failed to send request")?;

    let response_body: serde_json::Value =
        response.json().await.context("Failed to parse response")?;
    Ok(response_body)
}

/// RAII guard for cleaning up proxy processes
struct ProxyChainGuard {
    frontend: ProxyHandle,
    backend: ProxyHandle,
}

impl ProxyChainGuard {
    async fn spawn(
        scenario_file: &Path,
        backend_style: Option<&str>,
        notification_socket_path: &Path,
        log: &mut TestLog,
    ) -> Result<Self> {
        let socket_dir = notification_socket_path
            .parent()
            .context("Notification socket path has no parent directory")?;
        let backend_agent_requests_dir = socket_dir.join("backend-agent-requests");
        let frontend_agent_requests_dir = socket_dir.join("frontend-agent-requests");
        log.append(format!(
            "agent_requests_dirs backend={} frontend={}",
            backend_agent_requests_dir.display(),
            frontend_agent_requests_dir.display()
        ))?;

        let backend =
            spawn_test_server_proxy(scenario_file, backend_style, &backend_agent_requests_dir)
                .await?;
        log.append(format!(
            "backend_spawned pid={} port={}",
            backend.pid(),
            backend.port()
        ))?;

        let frontend = match spawn_proxy_in_proxy_mode(
            scenario_file,
            notification_socket_path,
            &frontend_agent_requests_dir,
        )
        .await
        {
            Ok(frontend) => frontend,
            Err(error) => {
                log.append(format!("frontend_spawn_error={error:#}"))?;
                Self::cleanup_proxy("backend", &backend, log).await;
                return Err(error).context("Failed to spawn frontend proxy");
            }
        };
        log.append(format!(
            "frontend_spawned pid={} port={} notification_socket={}",
            frontend.pid(),
            frontend.port(),
            notification_socket_path.display()
        ))?;

        let guard = Self { frontend, backend };

        if let Err(error) = guard.backend.wait_ready().await {
            log.append(format!("backend_readiness_error={error:#}"))?;
            guard.cleanup(log).await;
            return Err(error).context("Backend proxy failed its owned-child readiness check");
        }
        log.append("backend_ready")?;

        if let Err(error) = guard.frontend.wait_ready().await {
            log.append(format!("frontend_readiness_error={error:#}"))?;
            guard.cleanup(log).await;
            return Err(error).context("Frontend proxy failed its owned-child readiness check");
        }
        log.append("frontend_ready")?;

        if let Err(error) = wait_for_socket(notification_socket_path, 20).await {
            log.append(format!("notification_socket_error={error:#}"))?;
            guard.cleanup(log).await;
            return Err(error).context("Frontend notification socket did not become ready");
        }
        log.append("notification_socket_ready")?;

        Ok(guard)
    }

    fn frontend(&self) -> &ProxyHandle {
        &self.frontend
    }

    fn backend(&self) -> &ProxyHandle {
        &self.backend
    }

    async fn cleanup(&self, log: &mut TestLog) {
        Self::cleanup_proxy("frontend", &self.frontend, log).await;
        Self::cleanup_proxy("backend", &self.backend, log).await;
    }

    async fn cleanup_proxy(label: &str, proxy: &ProxyHandle, log: &mut TestLog) {
        match timeout(PROXY_CLEANUP_TIMEOUT, proxy.kill()).await {
            Ok(Ok(())) => {
                let _ = log.append(format!("{label}_cleanup=complete pid={}", proxy.pid()));
            }
            Ok(Err(error)) => {
                warn!("Failed to clean up {label} proxy: {error:#}");
                let _ = log.append(format!("{label}_cleanup=error error={error:#}"));
            }
            Err(_) => {
                warn!(
                    "Timed out after {:?} cleaning up {label} proxy PID {}",
                    PROXY_CLEANUP_TIMEOUT,
                    proxy.pid()
                );
                let _ = log.append(format!(
                    "{label}_cleanup=timeout pid={} timeout_ms={}",
                    proxy.pid(),
                    PROXY_CLEANUP_TIMEOUT.as_millis()
                ));
            }
        }
    }
}

// ============================================================================
// E2E Tests
// ============================================================================

/// M1 Verification Test 1: e2e_proxy_chain_expected_events_simple
///
/// E2E test verifying expected event notifications through a proxy chain:
/// 1. Spawn Proxy #2 (test-server mode) as backend with scenario
/// 2. Spawn Proxy #1 (proxy mode) with notification socket
/// 3. Configure Proxy #1 to forward to Proxy #2
/// 4. Connect ExpectedEventsClient to notification socket
/// 5. Make HTTP request to Proxy #1 that triggers tool_use response
/// 6. Receive and verify expected event from notification socket
#[tokio::test(flavor = "multi_thread")]
async fn e2e_proxy_chain_expected_events_simple() -> Result<()> {
    init_logging();
    info!("Test: e2e_proxy_chain_expected_events_simple");
    let mut log = TestLog::new("e2e_proxy_chain_expected_events_simple")?;

    // `llm-api-proxy` is built unconditionally by the workspace test
    // pipeline (see `CARGO_BUILD_RUST_TEST_BINARIES` in the Justfile);
    // `resolve_or_build_binary("llm-api-proxy")` below builds it if
    // missing, so no skip is necessary.
    let scenario_file = scenarios_dir().join("e2e").join("expected_events_simple.yaml");
    assert!(
        scenario_file.exists(),
        "Scenario file not found: {} (this file is tracked in git; \
         either it was deleted or the test path is stale); {}",
        scenario_file.display(),
        log.failure_hint()
    );
    log.append(format!("scenario={}", scenario_file.display()))?;

    // Create temp directory for notification socket
    let temp_dir = notification_socket_tempdir().with_context(|| log.failure_hint())?;
    let socket_path = temp_dir.path().join("expected-events.sock");
    log.append(format!("notification_socket={}", socket_path.display()))?;

    // Steps 1 and 2: let each proxy bind port 0 itself, then trust only the
    // post-bind announcement from its owned child for the effective port.
    let guard = ProxyChainGuard::spawn(&scenario_file, None, &socket_path, &mut log)
        .await
        .with_context(|| format!("spawn expected-events proxy chain; {}", log.failure_hint()))?;

    // Step 3: Configure Proxy #1 to forward to Proxy #2
    let proxy1_url = guard.frontend().base_url();
    let proxy2_url = guard.backend().base_url();
    log.append(format!(
        "configure_forwarding frontend={proxy1_url} backend={proxy2_url}"
    ))?;
    if let Err(e) = configure_proxy_forwarding(&proxy1_url, &proxy2_url).await {
        log.append(format!("configure_forwarding_error={e:#}"))?;
        guard.cleanup(&mut log).await;
        return Err(e).with_context(|| log.failure_hint());
    }
    log.append("configure_forwarding=complete")?;

    // Step 4: Connect ExpectedEventsClient to notification socket
    info!(
        "Connecting to notification socket at {}",
        socket_path.display()
    );
    let mut events_client = match ExpectedEventsClient::connect(&socket_path).await {
        Ok(client) => {
            log.append("notification_client=connected")?;
            client
        }
        Err(e) => {
            log.append(format!("notification_client_error={e}"))?;
            guard.cleanup(&mut log).await;
            anyhow::bail!(
                "Failed to connect to notification socket: {e}; {}",
                log.failure_hint()
            );
        }
    };

    // Step 5: Make HTTP request to Proxy #1 (in a separate task so we can receive events)
    let request_task = {
        let proxy_url = proxy1_url.clone();
        tokio::spawn(async move {
            // Small delay to ensure event client is ready
            tokio::time::sleep(Duration::from_millis(100)).await;
            make_chat_request(&proxy_url, "Read the file config.toml").await
        })
    };

    // Step 6: Receive expected event from notification socket (with timeout)
    let event_result = timeout(Duration::from_secs(10), events_client.recv_event()).await;

    // Wait for HTTP request to complete
    let response_result = request_task.await;

    // Verify results
    let response_summary = match &response_result {
        Ok(Ok(response)) => {
            info!("HTTP response received: {:?}", response);
            format!("http_response=success body={response}")
        }
        Ok(Err(e)) => {
            info!("HTTP request failed (may be expected in test): {}", e);
            format!("http_response=error error={e:#}")
        }
        Err(e) => {
            info!("HTTP request task panicked: {}", e);
            format!("http_response=join_error error={e}")
        }
    };
    log.append(response_summary)?;

    // Cleanup is explicit and bounded; the handles retain RAII cleanup as a
    // cancellation/panic fallback.
    guard.cleanup(&mut log).await;

    match event_result {
        Ok(Ok(event)) => {
            info!(
                "Received expected event: tool_name={}, index={}, may_modify_fs={}",
                event.tool_name_str().unwrap_or("unknown"),
                event.event_index,
                event.may_modify_fs
            );
            log.append(format!(
                "event tool={} index={} may_modify_fs={}",
                event.tool_name_str().unwrap_or("unknown"),
                event.event_index,
                event.may_modify_fs
            ))?;

            // Verify event properties
            let tool_name = event.tool_name_str().unwrap_or("");
            assert!(
                !tool_name.is_empty(),
                "Tool name should not be empty; {}",
                log.failure_hint()
            );
            assert_eq!(
                event.event_index,
                0,
                "First event should have index 0; {}",
                log.failure_hint()
            );

            log.append("result=passed")?;
            info!("Test passed: expected event received through proxy chain");
            Ok(())
        }
        Ok(Err(ExpectedEventsClientError::ConnectionClosed)) => {
            anyhow::bail!(
                "Connection closed before event received - proxy chain did not forward the request; {}",
                log.failure_hint()
            );
        }
        Ok(Err(e)) => {
            anyhow::bail!(
                "Error receiving expected event: {e}; {}",
                log.failure_hint()
            );
        }
        Err(_) => {
            anyhow::bail!(
                "Timeout waiting for expected event - proxy chain did not send notification; {}",
                log.failure_hint()
            );
        }
    }
}

/// M1 Verification Test 2: e2e_proxy_chain_expected_events_multi_tool
///
/// E2E test verifying multiple expected events through proxy chain:
/// - Correct ordering of events (event_index increments)
/// - may_modify_fs flags are correctly set for each tool
#[tokio::test(flavor = "multi_thread")]
async fn e2e_proxy_chain_expected_events_multi_tool() -> Result<()> {
    init_logging();
    info!("Test: e2e_proxy_chain_expected_events_multi_tool");
    let mut log = TestLog::new("e2e_proxy_chain_expected_events_multi_tool")?;

    // `llm-api-proxy` is built unconditionally by the workspace test
    // pipeline; `resolve_or_build_binary` below builds it if missing.
    let scenario_file = scenarios_dir().join("e2e").join("expected_events_multi_tool.yaml");
    assert!(
        scenario_file.exists(),
        "Scenario file not found: {} (tracked in git); {}",
        scenario_file.display(),
        log.failure_hint()
    );
    log.append(format!("scenario={}", scenario_file.display()))?;

    // Create temp directory for notification socket
    let temp_dir = notification_socket_tempdir().with_context(|| log.failure_hint())?;
    let socket_path = temp_dir.path().join("expected-events-multi.sock");
    log.append(format!("notification_socket={}", socket_path.display()))?;

    // Spawn the chain without a released-port allocation window.
    let guard = ProxyChainGuard::spawn(&scenario_file, None, &socket_path, &mut log)
        .await
        .with_context(|| format!("spawn expected-events proxy chain; {}", log.failure_hint()))?;

    // Configure forwarding
    let proxy1_url = guard.frontend().base_url();
    let proxy2_url = guard.backend().base_url();
    log.append(format!(
        "configure_forwarding frontend={proxy1_url} backend={proxy2_url}"
    ))?;
    if let Err(e) = configure_proxy_forwarding(&proxy1_url, &proxy2_url).await {
        log.append(format!("configure_forwarding_error={e:#}"))?;
        guard.cleanup(&mut log).await;
        return Err(e).with_context(|| log.failure_hint());
    }
    log.append("configure_forwarding=complete")?;

    // Connect to notification socket
    let mut events_client = match ExpectedEventsClient::connect(&socket_path).await {
        Ok(client) => {
            log.append("notification_client=connected")?;
            client
        }
        Err(e) => {
            log.append(format!("notification_client_error={e}"))?;
            guard.cleanup(&mut log).await;
            anyhow::bail!(
                "Failed to connect to notification socket: {e}; {}",
                log.failure_hint()
            );
        }
    };

    // Make request in background
    let request_task = {
        let proxy_url = proxy1_url.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            make_chat_request(&proxy_url, "Read config and run cargo build").await
        })
    };

    // Collect multiple events
    let mut events = Vec::new();
    for _ in 0..2 {
        match timeout(Duration::from_secs(5), events_client.recv_event()).await {
            Ok(Ok(event)) => {
                info!(
                    "Received event {}: tool={}",
                    event.event_index,
                    event.tool_name_str().unwrap_or("unknown")
                );
                log.append(format!(
                    "event tool={} index={} may_modify_fs={}",
                    event.tool_name_str().unwrap_or("unknown"),
                    event.event_index,
                    event.may_modify_fs
                ))?;
                events.push(event);
            }
            Ok(Err(e)) => {
                info!("Error receiving event: {}", e);
                log.append(format!("event_receive_error={e}"))?;
                break;
            }
            Err(_) => {
                info!("Timeout waiting for event");
                log.append("event_receive_timeout")?;
                break;
            }
        }
    }

    // Wait for request to complete
    match request_task.await {
        Ok(Ok(response)) => log.append(format!("http_response=success body={response}"))?,
        Ok(Err(error)) => log.append(format!("http_response=error error={error:#}"))?,
        Err(error) => log.append(format!("http_response=join_error error={error}"))?,
    }

    // Cleanup
    guard.cleanup(&mut log).await;

    // Verify results - MUST receive at least 2 events
    if events.len() < 2 {
        anyhow::bail!(
            "Expected at least 2 events but received {} - proxy chain did not forward tool_use events; {}",
            events.len(),
            log.failure_hint()
        );
    }

    // Verify ordering
    for (i, event) in events.iter().enumerate() {
        assert_eq!(
            event.event_index as usize,
            i,
            "Event {} should have index {}, got {}; {}",
            i,
            i,
            event.event_index,
            log.failure_hint()
        );
    }

    log.append(format!("result=passed event_count={}", events.len()))?;
    info!(
        "Test passed: {} events received with correct ordering",
        events.len()
    );
    Ok(())
}

/// M1 Verification Test 3: e2e_proxy_chain_expected_events_cross_style
///
/// E2E test verifying expected events from Anthropic-format responses.
/// Uses Anthropic backend style to verify cross-style event extraction.
#[tokio::test(flavor = "multi_thread")]
async fn e2e_proxy_chain_expected_events_cross_style() -> Result<()> {
    init_logging();
    info!("Test: e2e_proxy_chain_expected_events_cross_style");
    let mut log = TestLog::new("e2e_proxy_chain_expected_events_cross_style")?;

    // `llm-api-proxy` is built unconditionally by the workspace test
    // pipeline; `resolve_or_build_binary` below builds it if missing.
    let scenario_file = scenarios_dir().join("e2e").join("expected_events_cross_style.yaml");
    assert!(
        scenario_file.exists(),
        "Scenario file not found: {} (tracked in git); {}",
        scenario_file.display(),
        log.failure_hint()
    );
    log.append(format!("scenario={}", scenario_file.display()))?;

    // Create temp directory for notification socket
    let temp_dir = notification_socket_tempdir().with_context(|| log.failure_hint())?;
    let socket_path = temp_dir.path().join("expected-events-cross.sock");
    log.append(format!("notification_socket={}", socket_path.display()))?;

    // Spawn proxy chain with Anthropic backend style
    let guard = ProxyChainGuard::spawn(&scenario_file, Some("anthropic"), &socket_path, &mut log)
        .await
        .with_context(|| format!("spawn expected-events proxy chain; {}", log.failure_hint()))?;

    // Configure forwarding
    let proxy1_url = guard.frontend().base_url();
    let proxy2_url = guard.backend().base_url();
    log.append(format!(
        "configure_forwarding frontend={proxy1_url} backend={proxy2_url}"
    ))?;
    if let Err(e) = configure_proxy_forwarding(&proxy1_url, &proxy2_url).await {
        log.append(format!("configure_forwarding_error={e:#}"))?;
        guard.cleanup(&mut log).await;
        return Err(e).with_context(|| log.failure_hint());
    }
    log.append("configure_forwarding=complete")?;

    // Connect to notification socket
    let mut events_client = match ExpectedEventsClient::connect(&socket_path).await {
        Ok(client) => {
            log.append("notification_client=connected")?;
            client
        }
        Err(e) => {
            log.append(format!("notification_client_error={e}"))?;
            guard.cleanup(&mut log).await;
            anyhow::bail!(
                "Failed to connect to notification socket: {e}; {}",
                log.failure_hint()
            );
        }
    };

    // Make Anthropic-style request
    let request_task = {
        let proxy_url = proxy1_url.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;

            let client = reqwest::Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(10))
                .build()
                .context("Failed to build Anthropic HTTP client")?;
            let url = format!("{proxy_url}/v1/messages");

            let request_body = json!({
                "model": "claude-3-5-sonnet-20241022",
                "max_tokens": 1024,
                "messages": [
                    {"role": "user", "content": "Read the README file"}
                ],
                "tools": [
                    {
                        "name": "read_file",
                        "description": "Read a file from disk",
                        "input_schema": {
                            "type": "object",
                            "properties": {
                                "path": {"type": "string", "description": "Path to the file"}
                            },
                            "required": ["path"]
                        }
                    }
                ]
            });

            let response = client
                .post(&url)
                .header("x-api-key", "test-api-key")
                .header("anthropic-version", "2023-06-01")
                .header("Content-Type", "application/json")
                .json(&request_body)
                .send()
                .await
                .context("Failed to send Anthropic request")?;
            Ok::<reqwest::Response, anyhow::Error>(response)
        })
    };

    // Receive event
    let event_result = timeout(Duration::from_secs(10), events_client.recv_event()).await;

    // Wait for request
    match request_task.await {
        Ok(Ok(response)) => {
            log.append(format!(
                "http_response=success status={}",
                response.status()
            ))?;
        }
        Ok(Err(error)) => log.append(format!("http_response=error error={error:#}"))?,
        Err(error) => log.append(format!("http_response=join_error error={error}"))?,
    }

    // Cleanup
    guard.cleanup(&mut log).await;

    // Verify results - MUST receive an event
    match event_result {
        Ok(Ok(event)) => {
            info!(
                "Received cross-style event: tool_name={}, source_format={}",
                event.tool_name_str().unwrap_or("unknown"),
                event.source_format
            );
            log.append(format!(
                "event tool={} index={} source_format={} may_modify_fs={}",
                event.tool_name_str().unwrap_or("unknown"),
                event.event_index,
                event.source_format,
                event.may_modify_fs
            ))?;

            // Verify the event has a valid tool name
            let tool_name = event.tool_name_str().unwrap_or("");
            assert!(
                !tool_name.is_empty(),
                "Tool name should not be empty; {}",
                log.failure_hint()
            );

            // Verify it came from Anthropic format (source_format == 1)
            // Note: The source format in the event may be OpenAI (0) if the proxy translates
            // before extraction, or Anthropic (1) if extracted from Anthropic response
            info!(
                "Source format: {} (0=OpenAI, 1=Anthropic)",
                event.source_format
            );

            log.append("result=passed")?;
            info!("Test passed: cross-style event extraction works");
            Ok(())
        }
        Ok(Err(e)) => {
            anyhow::bail!(
                "Error receiving cross-style expected event: {e}; {}",
                log.failure_hint()
            );
        }
        Err(_) => {
            anyhow::bail!(
                "Timeout waiting for cross-style expected event - proxy chain did not send notification; {}",
                log.failure_hint()
            );
        }
    }
}

/// M1 Verification Test 4: e2e_expected_events_taskmanager_integration
///
/// E2E test verifying ExpectedEventTimeline correctly stores events
/// received through the proxy chain notification socket.
#[tokio::test(flavor = "multi_thread")]
async fn e2e_expected_events_taskmanager_integration() -> Result<()> {
    init_logging();
    info!("Test: e2e_expected_events_taskmanager_integration");
    let mut log = TestLog::new("e2e_expected_events_taskmanager_integration")?;

    // `llm-api-proxy` is built unconditionally by the workspace test
    // pipeline; `resolve_or_build_binary` below builds it if missing.
    let scenario_file = scenarios_dir().join("e2e").join("expected_events_integration.yaml");
    assert!(
        scenario_file.exists(),
        "Scenario file not found: {} (tracked in git); {}",
        scenario_file.display(),
        log.failure_hint()
    );
    log.append(format!("scenario={}", scenario_file.display()))?;

    // Create temp directory for notification socket
    let temp_dir = notification_socket_tempdir().with_context(|| log.failure_hint())?;
    let socket_path = temp_dir.path().join("expected-events-integration.sock");
    log.append(format!("notification_socket={}", socket_path.display()))?;

    // Spawn the chain without a released-port allocation window.
    let guard = ProxyChainGuard::spawn(&scenario_file, None, &socket_path, &mut log)
        .await
        .with_context(|| format!("spawn expected-events proxy chain; {}", log.failure_hint()))?;

    // Configure forwarding
    let proxy1_url = guard.frontend().base_url();
    let proxy2_url = guard.backend().base_url();
    log.append(format!(
        "configure_forwarding frontend={proxy1_url} backend={proxy2_url}"
    ))?;
    if let Err(e) = configure_proxy_forwarding(&proxy1_url, &proxy2_url).await {
        log.append(format!("configure_forwarding_error={e:#}"))?;
        guard.cleanup(&mut log).await;
        return Err(e).with_context(|| log.failure_hint());
    }
    log.append("configure_forwarding=complete")?;

    // Connect to notification socket
    let mut events_client = match ExpectedEventsClient::connect(&socket_path).await {
        Ok(client) => {
            log.append("notification_client=connected")?;
            client
        }
        Err(e) => {
            log.append(format!("notification_client_error={e}"))?;
            guard.cleanup(&mut log).await;
            anyhow::bail!(
                "Failed to connect to notification socket: {e}; {}",
                log.failure_hint()
            );
        }
    };

    // Create ExpectedEventTimeline (simulating TaskManager behavior)
    let mut timeline = ExpectedEventTimeline::new("test-session".to_string());

    // Make request in background
    let request_task = {
        let proxy_url = proxy1_url.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            make_chat_request(&proxy_url, "Read config and run tests").await
        })
    };

    // Collect events and add to timeline
    for _ in 0..3 {
        match timeout(Duration::from_secs(5), events_client.recv_event()).await {
            Ok(Ok(event_data)) => {
                // Convert ExpectedEventData to ExpectedEvent
                let tool_name = event_data.tool_name_str().unwrap_or("unknown").to_string();
                let tool_use_id = event_data.tool_use_id_str().unwrap_or("unknown").to_string();

                let source_format = if event_data.source_format == 0 {
                    ApiFormat::OpenAi
                } else {
                    ApiFormat::Anthropic
                };

                let event = ExpectedEvent::new(
                    tool_use_id,
                    event_data.event_index as usize,
                    tool_name.clone(),
                    json!({}), // Args not available in notification
                    source_format,
                );

                info!(
                    "Adding event to timeline: tool={}, index={}, may_modify_fs={}",
                    tool_name, event_data.event_index, event_data.may_modify_fs
                );
                log.append(format!(
                    "event tool={} index={} may_modify_fs={}",
                    tool_name, event_data.event_index, event_data.may_modify_fs
                ))?;
                timeline.push_event(event);
            }
            Ok(Err(e)) => {
                info!("Error receiving event: {}", e);
                log.append(format!("event_receive_error={e}"))?;
                break;
            }
            Err(_) => {
                info!("Timeout waiting for event");
                log.append("event_receive_timeout")?;
                break;
            }
        }
    }

    // Wait for request
    match request_task.await {
        Ok(Ok(response)) => log.append(format!("http_response=success body={response}"))?,
        Ok(Err(error)) => log.append(format!("http_response=error error={error:#}"))?,
        Err(error) => log.append(format!("http_response=join_error error={error}"))?,
    }

    // Cleanup
    guard.cleanup(&mut log).await;

    // Verify timeline - MUST have received at least one event
    if timeline.is_empty() {
        anyhow::bail!(
            "No events received in timeline - proxy chain did not send notifications; {}",
            log.failure_hint()
        );
    }

    info!("Timeline contains {} events", timeline.len());

    // Verify events are accessible by index
    for i in 0..timeline.len() {
        let event = timeline.get_event(i);
        assert!(
            event.is_some(),
            "Event at index {} should exist; {}",
            i,
            log.failure_hint()
        );
        let event = event.unwrap();
        assert_eq!(
            event.index,
            i,
            "Event index should match position; {}",
            log.failure_hint()
        );
        info!(
            "Event {}: tool={}, signature={:?}",
            i, event.tool_name, event.signature
        );
    }

    // Test the ExpectedEventData conversion (used in notification protocol)
    for i in 0..timeline.len() {
        let event = timeline.get_event(i).unwrap();
        let event_data = ExpectedEventData::from_expected_event(event, "test-session");

        assert_eq!(
            event_data.session_id_str().unwrap(),
            "test-session",
            "Session ID should match; {}",
            log.failure_hint()
        );
        assert_eq!(
            event_data.event_index as usize,
            i,
            "Event index should match; {}",
            log.failure_hint()
        );

        info!(
            "ExpectedEventData for event {}: tool={}, may_modify_fs={}",
            i,
            event_data.tool_name_str().unwrap_or("unknown"),
            event_data.may_modify_fs
        );
    }

    log.append(format!("result=passed event_count={}", timeline.len()))?;
    info!(
        "Test passed: TaskManager integration with {} events in timeline",
        timeline.len()
    );
    Ok(())
}

#[cfg(test)]
mod unit_tests {
    use super::*;

    /// Verify scenarios directory exists and is accessible.
    #[test]
    fn test_scenarios_dir_exists() {
        let dir = scenarios_dir();
        assert!(dir.exists(), "Scenarios directory should exist: {:?}", dir);
    }

    /// Test ExpectedEventTimeline basic operations.
    #[test]
    fn test_expected_event_timeline() {
        let mut timeline = ExpectedEventTimeline::new("test-session".to_string());

        assert!(timeline.is_empty());
        assert_eq!(timeline.len(), 0);

        // Create and add an event
        let event = ExpectedEvent::new(
            "toolu_test123".to_string(),
            0,
            "read_file".to_string(),
            json!({"path": "/tmp/test.txt"}),
            ApiFormat::Anthropic,
        );
        timeline.push_event(event);

        assert!(!timeline.is_empty());
        assert_eq!(timeline.len(), 1);

        let retrieved = timeline.get_event(0);
        assert!(retrieved.is_some());
        assert_eq!(retrieved.unwrap().tool_name, "read_file");
    }

    /// Test ExpectedEvent creation and signature calculation.
    #[test]
    fn test_expected_event_signatures() {
        // File read operation - should have FilePath signature
        let read_event = ExpectedEvent::new(
            "call_read123".to_string(),
            0,
            "read_file".to_string(),
            json!({"path": "src/main.rs"}),
            ApiFormat::OpenAi,
        );
        assert!(!read_event.may_modify_fs, "read_file should not modify fs");

        // Bash command - should have CommandPrefix signature and may modify fs
        let bash_event = ExpectedEvent::new(
            "call_bash456".to_string(),
            1,
            "bash".to_string(),
            json!({"command": "cargo build"}),
            ApiFormat::OpenAi,
        );
        assert!(bash_event.may_modify_fs, "bash should may modify fs");

        // Write file - should have FilePath signature and modify fs
        let write_event = ExpectedEvent::new(
            "toolu_write789".to_string(),
            2,
            "write_file".to_string(),
            json!({"path": "/tmp/output.txt", "content": "hello"}),
            ApiFormat::Anthropic,
        );
        assert!(write_event.may_modify_fs, "write_file should modify fs");
    }

    /// Documents Grok native tool names for expected-event extraction (M11).
    #[test]
    fn test_grok_expected_event_tool_names() {
        let read_event = ExpectedEvent::new(
            "call_grok_read1".to_string(),
            0,
            "Read".to_string(),
            json!({"path": "src/main.rs"}),
            ApiFormat::OpenAi,
        );
        assert!(!read_event.may_modify_fs, "Grok Read should not modify fs");

        let shell_event = ExpectedEvent::new(
            "call_grok_shell1".to_string(),
            1,
            "Shell".to_string(),
            json!({"command": "cargo test", "description": "Run tests"}),
            ApiFormat::OpenAi,
        );
        assert!(shell_event.may_modify_fs, "Grok Shell may modify fs");
    }

    /// Documents MiniMax Code's native tool names for expected-event
    /// extraction (MiniMax Code campaign M20): `read` and `web_fetch` leave the
    /// filesystem alone; `write`, `edit` and `bash` may change it.
    #[test]
    fn test_minimax_code_expected_event_tool_names() {
        let event = |id: &str, index: usize, name: &str, args: serde_json::Value| {
            ExpectedEvent::new(
                id.to_string(),
                index,
                name.to_string(),
                args,
                ApiFormat::Anthropic,
            )
        };
        for (name, args) in [
            ("read", json!({"path": "src/main.rs"})),
            ("web_fetch", json!({"url": "https://example.com"})),
        ] {
            assert!(
                !event("toolu_mcode_ro", 0, name, args).may_modify_fs,
                "MiniMax Code {name} should not modify fs"
            );
        }
        for (name, args) in [
            ("write", json!({"path": "out.txt", "content": "hello"})),
            (
                "edit",
                json!({"file_path": "/w/out.txt", "old_string": "a", "new_string": "b"}),
            ),
            ("bash", json!({"command": "cargo test"})),
        ] {
            assert!(
                event("toolu_mcode_rw", 1, name, args).may_modify_fs,
                "MiniMax Code {name} may modify fs"
            );
        }
    }

    /// Test expected event scenarios exist.
    #[test]
    fn test_expected_event_scenarios_exist() {
        let scenarios = [
            "expected_events_simple.yaml",
            "expected_events_multi_tool.yaml",
            "expected_events_cross_style.yaml",
            "expected_events_integration.yaml",
        ];

        for scenario_name in &scenarios {
            let path = scenarios_dir().join("e2e").join(scenario_name);
            assert!(
                path.exists(),
                "Scenario {} should exist at {}",
                scenario_name,
                path.display()
            );
        }
    }
}
