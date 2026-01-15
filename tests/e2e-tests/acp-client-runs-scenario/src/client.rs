// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! TestAcpClient implementation of the ACP Client trait.
//!
//! This module implements the `agent_client_protocol::Client` trait for testing
//! purposes. It handles file system operations, terminal management, and permission
//! requests from the ACP agent, executing them in the test environment while
//! validating against scenario expectations.

use crate::TestContext;
use agent_client_protocol as acp;
use anyhow::Result;
use std::sync::Arc;
use tokio::sync::Mutex;
use tracing::debug;

/// Test implementation of the ACP Client trait
pub struct TestAcpClient {
    /// Test context shared across handlers
    context: Arc<Mutex<TestContext>>,
}

impl TestAcpClient {
    /// Create a new test ACP client
    pub fn new(context: Arc<Mutex<TestContext>>) -> Self {
        Self { context }
    }

    /// Get a reference to the test context
    pub fn context(&self) -> &Arc<Mutex<TestContext>> {
        &self.context
    }
}

// Stub implementation - will be completed in next steps
#[async_trait::async_trait(?Send)]
impl acp::Client for TestAcpClient {
    async fn session_notification(&self, args: acp::SessionNotification) -> Result<(), acp::Error> {
        debug!("Received session notification: {:?}", args);
        // Will implement full matching logic
        Ok(())
    }

    async fn request_permission(
        &self,
        args: acp::RequestPermissionRequest,
    ) -> Result<acp::RequestPermissionResponse, acp::Error> {
        debug!("Permission requested for tool: {:?}", args.tool_call);
        // Stub: approve all permissions for now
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
        debug!(
            "File read requested: {} (line={:?}, limit={:?})",
            args.path.display(),
            args.line,
            args.limit
        );

        let ctx = self.context.lock().await;

        // Read file using the filesystem manager
        // The manager will use scenario expectations if available, or read from disk
        let content = ctx
            .filesystem_manager
            .read_text_file(&args.path, args.line, args.limit)
            .await
            .map_err(|e| {
                debug!("File read failed: {}", e);
                acp::Error::internal_error()
            })?;

        debug!("File read successful: {} bytes", content.len());

        Ok(acp::ReadTextFileResponse {
            content,
            meta: None,
        })
    }

    async fn write_text_file(
        &self,
        args: acp::WriteTextFileRequest,
    ) -> Result<acp::WriteTextFileResponse, acp::Error> {
        debug!(
            "File write requested: {} ({} bytes)",
            args.path.display(),
            args.content.len()
        );

        let mut ctx = self.context.lock().await;

        // Write file using the filesystem manager
        ctx.filesystem_manager
            .write_text_file(&args.path, &args.content)
            .await
            .map_err(|e| {
                debug!("File write failed: {}", e);
                acp::Error::internal_error()
            })?;

        // Record the write operation for tracking
        ctx.filesystem_manager.record_write(&args.path, args.content.clone());

        // Track the file operation for diagnostics
        ctx.record_file_operation("write", &args.path);

        debug!("File write successful");

        Ok(acp::WriteTextFileResponse { meta: None })
    }

    async fn create_terminal(
        &self,
        args: acp::CreateTerminalRequest,
    ) -> Result<acp::CreateTerminalResponse, acp::Error> {
        debug!(
            "Terminal creation requested: {} (args: {:?})",
            args.command, args.args
        );

        let mut ctx = self.context.lock().await;

        // For now, we don't map tool_call_id from the request
        // In a full implementation, we'd need to track which terminal corresponds to which tool call
        let terminal_id = ctx
            .terminal_manager
            .create_terminal(
                args.command.clone(),
                args.args.clone(),
                args.cwd.clone(),
                args.output_byte_limit,
                None, // tool_call_id - would need to be tracked from context
            )
            .await
            .map_err(|_| acp::Error::internal_error())?;

        debug!("Created terminal: {}", terminal_id);

        Ok(acp::CreateTerminalResponse {
            terminal_id,
            meta: None,
        })
    }

    async fn terminal_output(
        &self,
        args: acp::TerminalOutputRequest,
    ) -> Result<acp::TerminalOutputResponse, acp::Error> {
        debug!("Terminal output requested for: {}", args.terminal_id);

        let mut ctx = self.context.lock().await;

        let (output, truncated, exit_status) = ctx
            .terminal_manager
            .get_output(&args.terminal_id)
            .await
            .map_err(|_| acp::Error::internal_error())?;

        debug!(
            "Terminal {} output: {} bytes, truncated={}, exited={}",
            args.terminal_id,
            output.len(),
            truncated,
            exit_status.is_some()
        );

        Ok(acp::TerminalOutputResponse {
            output,
            truncated,
            exit_status,
            meta: None,
        })
    }

    async fn wait_for_terminal_exit(
        &self,
        args: acp::WaitForTerminalExitRequest,
    ) -> Result<acp::WaitForTerminalExitResponse, acp::Error> {
        debug!("Wait for terminal exit requested: {}", args.terminal_id);

        let mut ctx = self.context.lock().await;

        let exit_status = ctx
            .terminal_manager
            .wait_for_exit(&args.terminal_id)
            .await
            .map_err(|_| acp::Error::internal_error())?;

        debug!(
            "Terminal {} exited with code={:?}, signal={:?}",
            args.terminal_id, exit_status.exit_code, exit_status.signal
        );

        Ok(acp::WaitForTerminalExitResponse {
            exit_status,
            meta: None,
        })
    }

    async fn kill_terminal_command(
        &self,
        args: acp::KillTerminalCommandRequest,
    ) -> Result<acp::KillTerminalCommandResponse, acp::Error> {
        debug!("Terminal kill requested: {}", args.terminal_id);

        let mut ctx = self.context.lock().await;

        ctx.terminal_manager
            .kill_terminal(&args.terminal_id)
            .await
            .map_err(|_| acp::Error::internal_error())?;

        debug!("Killed terminal: {}", args.terminal_id);

        Ok(acp::KillTerminalCommandResponse { meta: None })
    }

    async fn release_terminal(
        &self,
        args: acp::ReleaseTerminalRequest,
    ) -> Result<acp::ReleaseTerminalResponse, acp::Error> {
        debug!("Terminal release requested: {}", args.terminal_id);

        let mut ctx = self.context.lock().await;

        ctx.terminal_manager
            .release_terminal(&args.terminal_id)
            .await
            .map_err(|_| acp::Error::internal_error())?;

        debug!("Released terminal: {}", args.terminal_id);

        Ok(acp::ReleaseTerminalResponse { meta: None })
    }

    async fn ext_method(&self, _args: acp::ExtRequest) -> Result<acp::ExtResponse, acp::Error> {
        Err(acp::Error::method_not_found())
    }

    async fn ext_notification(&self, _args: acp::ExtNotification) -> Result<(), acp::Error> {
        Ok(())
    }
}
