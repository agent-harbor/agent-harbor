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
        debug!("File read requested: {}", args.path.display());
        // Stub implementation
        Err(acp::Error::method_not_found())
    }

    async fn write_text_file(
        &self,
        args: acp::WriteTextFileRequest,
    ) -> Result<acp::WriteTextFileResponse, acp::Error> {
        debug!("File write requested: {}", args.path.display());
        // Stub implementation
        Err(acp::Error::method_not_found())
    }

    async fn create_terminal(
        &self,
        args: acp::CreateTerminalRequest,
    ) -> Result<acp::CreateTerminalResponse, acp::Error> {
        debug!("Terminal creation requested: {}", args.command);
        // Stub implementation
        Err(acp::Error::method_not_found())
    }

    async fn terminal_output(
        &self,
        args: acp::TerminalOutputRequest,
    ) -> Result<acp::TerminalOutputResponse, acp::Error> {
        debug!("Terminal output requested for: {}", args.terminal_id);
        // Stub implementation
        Err(acp::Error::method_not_found())
    }

    async fn wait_for_terminal_exit(
        &self,
        args: acp::WaitForTerminalExitRequest,
    ) -> Result<acp::WaitForTerminalExitResponse, acp::Error> {
        debug!("Wait for terminal exit requested: {}", args.terminal_id);
        // Stub implementation
        Err(acp::Error::method_not_found())
    }

    async fn kill_terminal_command(
        &self,
        args: acp::KillTerminalCommandRequest,
    ) -> Result<acp::KillTerminalCommandResponse, acp::Error> {
        debug!("Terminal kill requested: {}", args.terminal_id);
        // Stub implementation
        Err(acp::Error::method_not_found())
    }

    async fn release_terminal(
        &self,
        args: acp::ReleaseTerminalRequest,
    ) -> Result<acp::ReleaseTerminalResponse, acp::Error> {
        debug!("Terminal release requested: {}", args.terminal_id);
        // Stub implementation
        Err(acp::Error::method_not_found())
    }

    async fn ext_method(&self, _args: acp::ExtRequest) -> Result<acp::ExtResponse, acp::Error> {
        Err(acp::Error::method_not_found())
    }

    async fn ext_notification(&self, _args: acp::ExtNotification) -> Result<(), acp::Error> {
        Ok(())
    }
}
