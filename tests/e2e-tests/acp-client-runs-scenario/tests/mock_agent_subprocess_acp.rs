// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration test for mock-agent ACP via subprocess.
//!
//! This test verifies that mock-agent can be spawned as a subprocess
//! and communicated with via ACP over stdin/stdout.

use agent_client_protocol as acp;
use agent_client_protocol::Agent;
use agent_client_protocol_schema::{
    ClientCapabilities, ContentBlock, InitializeRequest, NewSessionRequest, PromptRequest,
    TextContent,
};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::process::Command;
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};
use tracing::{debug, info};

fn scenarios_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("scenarios")
}

/// Minimal test client that records session notifications.
#[derive(Clone, Default)]
struct MinimalTestClient {
    notifications: Arc<tokio::sync::Mutex<Vec<acp::SessionNotification>>>,
}

#[async_trait::async_trait(?Send)]
impl acp::Client for MinimalTestClient {
    async fn session_notification(&self, args: acp::SessionNotification) -> Result<(), acp::Error> {
        debug!("Received session notification: {:?}", args.update);
        self.notifications.lock().await.push(args);
        Ok(())
    }

    async fn request_permission(
        &self,
        args: acp::RequestPermissionRequest,
    ) -> Result<acp::RequestPermissionResponse, acp::Error> {
        debug!("Permission requested, auto-allowing first option");
        if args.options.is_empty() {
            return Err(acp::Error::internal_error());
        }
        Ok(acp::RequestPermissionResponse {
            outcome: acp::RequestPermissionOutcome::Selected {
                option_id: args.options[0].id.clone(),
            },
            meta: None,
        })
    }

    async fn read_text_file(
        &self,
        args: acp::ReadTextFileRequest,
    ) -> Result<acp::ReadTextFileResponse, acp::Error> {
        debug!("Read text file: {}", args.path.display());
        // Return empty content for now - we're just testing connectivity
        Ok(acp::ReadTextFileResponse {
            content: "test content".to_string(),
            meta: None,
        })
    }

    async fn write_text_file(
        &self,
        args: acp::WriteTextFileRequest,
    ) -> Result<acp::WriteTextFileResponse, acp::Error> {
        debug!(
            "Write text file: {} ({} bytes)",
            args.path.display(),
            args.content.len()
        );
        Ok(acp::WriteTextFileResponse { meta: None })
    }

    async fn create_terminal(
        &self,
        args: acp::CreateTerminalRequest,
    ) -> Result<acp::CreateTerminalResponse, acp::Error> {
        debug!("Create terminal: {}", args.command);
        Ok(acp::CreateTerminalResponse {
            terminal_id: "test-terminal".to_string().into(),
            meta: None,
        })
    }

    async fn terminal_output(
        &self,
        _args: acp::TerminalOutputRequest,
    ) -> Result<acp::TerminalOutputResponse, acp::Error> {
        Ok(acp::TerminalOutputResponse {
            output: "command output".to_string(),
            truncated: false,
            exit_status: Some(acp::TerminalExitStatus {
                exit_code: Some(0),
                signal: None,
                meta: None,
            }),
            meta: None,
        })
    }

    async fn wait_for_terminal_exit(
        &self,
        _args: acp::WaitForTerminalExitRequest,
    ) -> Result<acp::WaitForTerminalExitResponse, acp::Error> {
        Ok(acp::WaitForTerminalExitResponse {
            exit_status: acp::TerminalExitStatus {
                exit_code: Some(0),
                signal: None,
                meta: None,
            },
            meta: None,
        })
    }

    async fn kill_terminal_command(
        &self,
        _args: acp::KillTerminalCommandRequest,
    ) -> Result<acp::KillTerminalCommandResponse, acp::Error> {
        Ok(acp::KillTerminalCommandResponse { meta: None })
    }

    async fn release_terminal(
        &self,
        _args: acp::ReleaseTerminalRequest,
    ) -> Result<acp::ReleaseTerminalResponse, acp::Error> {
        Ok(acp::ReleaseTerminalResponse { meta: None })
    }

    async fn ext_method(&self, _args: acp::ExtRequest) -> Result<acp::ExtResponse, acp::Error> {
        Err(acp::Error::method_not_found())
    }

    async fn ext_notification(&self, _args: acp::ExtNotification) -> Result<(), acp::Error> {
        Ok(())
    }
}

/// Test ACP communication with mock-agent subprocess.
#[tokio::test(flavor = "multi_thread")]
async fn test_mock_agent_subprocess_acp() {
    // Skip if mock-agent is not available
    if which::which("mock-agent").is_err() {
        tracing::warn!("SKIP: mock-agent binary not found");
        return;
    }

    let scenario_path = scenarios_dir().join("fs_verification/write_marker.yaml");
    if !scenario_path.exists() {
        tracing::warn!(
            "SKIP: Scenario file not found at {}",
            scenario_path.display()
        );
        return;
    }

    info!("Starting mock-agent subprocess test");

    // Spawn mock-agent with scenario
    let mut child = Command::new("mock-agent")
        .arg("--scenario")
        .arg(&scenario_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("Failed to spawn mock-agent");

    info!("Mock-agent spawned with PID: {:?}", child.id());

    // Get stdin/stdout handles
    let stdin = child.stdin.take().expect("Failed to get stdin");
    let stdout = child.stdout.take().expect("Failed to get stdout");

    info!("Got stdin/stdout handles");

    // Run in LocalSet for ACP
    let local = tokio::task::LocalSet::new();
    let result = local
        .run_until(async {
            let test_client = MinimalTestClient::default();

            info!("Creating ACP client connection...");
            let (connection, io_task) = acp::ClientSideConnection::new(
                test_client.clone(),
                stdin.compat_write(),
                stdout.compat(),
                |fut| {
                    tokio::task::spawn_local(fut);
                },
            );

            // Spawn IO task
            tokio::task::spawn_local(async move {
                if let Err(e) = io_task.await {
                    tracing::error!("ACP IO task failed: {}", e);
                }
            });

            info!("Sending initialize request...");

            // Set a timeout for the initialize request
            let init_result = tokio::time::timeout(
                Duration::from_secs(5),
                connection.initialize(InitializeRequest {
                    protocol_version: agent_client_protocol_schema::VERSION,
                    client_capabilities: ClientCapabilities::default(),
                    meta: None,
                }),
            )
            .await;

            let init_response = match init_result {
                Ok(Ok(response)) => {
                    info!("Initialize successful: {:?}", response);
                    response
                }
                Ok(Err(e)) => {
                    return Err(anyhow::anyhow!("Initialize failed: {}", e));
                }
                Err(_) => {
                    return Err(anyhow::anyhow!("Initialize timed out"));
                }
            };

            info!("Agent capabilities: {:?}", init_response.agent_capabilities);

            // Create a new session
            info!("Creating new session...");
            let session_result = tokio::time::timeout(
                Duration::from_secs(5),
                connection.new_session(NewSessionRequest {
                    mcp_servers: vec![],
                    cwd: PathBuf::from("/tmp"),
                    meta: None,
                }),
            )
            .await;

            let session_response = match session_result {
                Ok(Ok(response)) => {
                    info!("New session created: {:?}", response);
                    response
                }
                Ok(Err(e)) => {
                    return Err(anyhow::anyhow!("New session failed: {}", e));
                }
                Err(_) => {
                    return Err(anyhow::anyhow!("New session timed out"));
                }
            };

            // Send a prompt
            info!("Sending prompt...");
            let prompt_result = tokio::time::timeout(
                Duration::from_secs(10),
                connection.prompt(PromptRequest {
                    session_id: session_response.session_id.clone(),
                    prompt: vec![ContentBlock::Text(TextContent {
                        annotations: None,
                        text: "Create a marker file".to_string(),
                        meta: None,
                    })],
                    meta: None,
                }),
            )
            .await;

            match prompt_result {
                Ok(Ok(response)) => {
                    info!("Prompt response: {:?}", response);
                }
                Ok(Err(e)) => {
                    return Err(anyhow::anyhow!("Prompt failed: {}", e));
                }
                Err(_) => {
                    return Err(anyhow::anyhow!("Prompt timed out"));
                }
            }

            // Check notifications received
            let notifications = test_client.notifications.lock().await;
            info!("Received {} notifications", notifications.len());

            Ok::<(), anyhow::Error>(())
        })
        .await;

    // Kill the child process
    let _ = child.kill().await;

    // Report result
    match result {
        Ok(()) => {
            info!("Test passed!");
        }
        Err(e) => {
            panic!("Test failed: {}", e);
        }
    }
}
