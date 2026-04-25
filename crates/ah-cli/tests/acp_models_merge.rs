// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration test: access-point merges models from multiple upstream agents and preserves
//! agent prefixes (including agentInfo.name when provided).
//!
//! Layout:
//! - Launch `ah agent access-point` with two upstreams:
//!     1) mock-agent with a scenario that advertises two models.
//!     2) opencode-local acp (requires `opencode-local` on PATH); test is skipped if missing.
//! - Launch `ah acp --uds <socket> --daemonize disabled` and speak ACP over its stdio.
//! - Call initialize + session/new, then assert the merged model list contains
//!   prefixed entries from both upstreams (at least 2 from opencode).

use std::{path::PathBuf, process::Stdio, time::Duration};

use agent_client_protocol::{
    Agent, ClientCapabilities, ClientSideConnection, Error as AcpError, InitializeRequest,
    InitializeResponse, NewSessionRequest, RequestPermissionOutcome, RequestPermissionRequest,
    RequestPermissionResponse, SessionNotification,
};
use scopeguard::defer;
use tokio::{fs, process::Command, task::LocalSet};

fn which(bin: &str) -> bool {
    which::which(bin).is_ok()
}

fn ah_bin() -> PathBuf {
    assert_cmd::cargo::cargo_bin("ah")
}

/// Tests access-point merges models from multiple agents with prefixes.
#[tokio::test]
async fn access_point_merges_models_with_prefixes() -> anyhow::Result<()> {
    ci_skip_tracker::skip_in_ci_result!(
        "Access-point model merge test requires running agents not available in CI"
    );

    if !which("opencode-local") {
        tracing::info!("skipping: opencode-local not on PATH");
        return Ok(());
    }
    if !which("mock-agent") {
        tracing::info!("skipping: required binary (mock-agent) not on PATH");
        return Ok(());
    }

    let tmp = tempfile::tempdir()?;
    let uds_path = tmp.path().join("acp.sock");
    let scenario_path = tmp.path().join("scenario_models.yaml");

    // Scenario with two mock models
    let scenario = r#"
name: mock_models
tags: [acp]
acp:
  unstable: true
  models:
    - modelId: mock-fast-1
      name: Mock Fast
    - modelId: mock-smart-1
      name: Mock Smart
timeline: []
"#;
    fs::write(&scenario_path, scenario).await?;

    // Spawn access-point with mock-agent + opencode
    let mut ap = Command::new(ah_bin());
    ap.arg("agent")
        .arg("access-point")
        .arg("--acp-standard-agents")
        .arg("false")
        .arg("--acp-uds")
        .arg(&uds_path)
        .arg("--acp-agent-cmd")
        .arg(format!("mock-agent --scenario {}", scenario_path.display()))
        .arg("--fs-snapshots")
        .arg("disable")
        .arg("--acp-agent-cmd")
        .arg("opencode-local acp")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());
    let mut ap_child = ap.spawn()?;
    defer! { let _ = ap_child.start_kill(); }

    // Wait for socket - longer timeout for concurrent test scenarios
    // Under high parallel test load, daemon startup can be significantly slower
    for _ in 0..100 {
        if uds_path.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        uds_path.exists(),
        "access-point socket not created (waited 10s)"
    );

    // Spawn ah acp connected to that socket
    let mut ah = Command::new(ah_bin());
    ah.arg("acp")
        .arg("server")
        .arg("--endpoint")
        .arg(&uds_path)
        .arg("--uds")
        .arg("--daemonize")
        .arg("disabled")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    let mut ah_child = ah.spawn()?;
    let ah_stdin = ah_child.stdin.take().expect("ah stdin");
    let ah_stdout = ah_child.stdout.take().expect("ah stdout");
    defer! { let _ = ah_child.start_kill(); }

    // Build ACP client over ah acp stdio using a LocalSet (RPC uses !Send)
    let local = LocalSet::new();
    let result = local
        .run_until(async move {
            let (client, io_task) = ClientSideConnection::new(
                TestClient,
                tokio_util::compat::TokioAsyncWriteCompatExt::compat_write(ah_stdin),
                tokio_util::compat::TokioAsyncReadCompatExt::compat(ah_stdout),
                |fut| {
                    tokio::task::spawn_local(async move {
                        let _ = fut.await;
                    });
                },
            );
            tokio::task::spawn_local(io_task);

            let init_resp: InitializeResponse = client
                .initialize(InitializeRequest {
                    protocol_version: agent_client_protocol::VERSION,
                    client_capabilities: ClientCapabilities::default(),
                    meta: None,
                })
                .await?;

            assert_eq!(init_resp.protocol_version, agent_client_protocol::VERSION);

            let session = client
                .new_session(NewSessionRequest {
                    cwd: PathBuf::from("/"),
                    mcp_servers: vec![],
                    meta: None,
                })
                .await?;

            let models = session
                .models
                .as_ref()
                .map(|m| &m.available_models)
                .cloned()
                .unwrap_or_default();

            let has_mock = models.iter().any(|m| m.model_id.0.starts_with("mock-"));
            let opencode_count = models
                .iter()
                .filter(|m| m.model_id.0.to_lowercase().starts_with("opencode/"))
                .count();

            assert!(
                has_mock,
                "mock models missing from merged list: {:?}",
                models
            );
            assert!(
                opencode_count >= 2,
                "opencode models missing from merged list (count: {}). models: {:?}",
                opencode_count,
                models
            );

            Ok::<(), anyhow::Error>(())
        })
        .await;

    result
}

#[derive(Clone, Default)]
struct TestClient;

#[async_trait::async_trait(?Send)]
impl agent_client_protocol::Client for TestClient {
    async fn request_permission(
        &self,
        _args: RequestPermissionRequest,
    ) -> Result<RequestPermissionResponse, AcpError> {
        Ok(RequestPermissionResponse {
            outcome: RequestPermissionOutcome::Cancelled,
            meta: None,
        })
    }

    async fn session_notification(&self, _args: SessionNotification) -> Result<(), AcpError> {
        Ok(())
    }
}
