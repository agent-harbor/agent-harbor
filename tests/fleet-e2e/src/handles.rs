// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Process and resource handles for fleet test components.
//!
//! These handles manage the lifecycle of access points and executors,
//! providing proper cleanup on drop.

use ah_domain_types::OperatingSystem;
use anyhow::{Context, Result};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitStatus;
use tokio::process::Child;
use tokio::sync::oneshot;

/// Handle for a running access point process.
///
/// The access point provides:
/// - REST API server for task management
/// - SSE endpoint for event streaming
/// - QUIC listener for executor enrollment
/// - HTTP CONNECT proxy for SSH tunneling
#[derive(Debug)]
pub struct AccessPointHandle {
    /// Process handle (None if mock mode).
    child: Option<Child>,
    /// REST API address.
    rest_addr: SocketAddr,
    /// QUIC listener address for fleet services.
    fleet_addr: Option<SocketAddr>,
    /// Unique test ID for isolation.
    test_id: String,
    /// Shutdown signal sender.
    shutdown_tx: Option<oneshot::Sender<()>>,
    /// Whether the process has been stopped.
    stopped: bool,
}

impl AccessPointHandle {
    /// Create a new access point handle.
    pub fn new(
        child: Option<Child>,
        rest_addr: SocketAddr,
        fleet_addr: Option<SocketAddr>,
        test_id: String,
    ) -> Self {
        Self {
            child,
            rest_addr,
            fleet_addr,
            test_id,
            shutdown_tx: None,
            stopped: false,
        }
    }

    /// Create a mock access point handle (no real process).
    pub fn mock(rest_addr: SocketAddr, test_id: String) -> Self {
        Self::new(None, rest_addr, None, test_id)
    }

    /// Set the shutdown signal sender for graceful shutdown.
    pub fn with_shutdown_tx(mut self, tx: oneshot::Sender<()>) -> Self {
        self.shutdown_tx = Some(tx);
        self
    }

    /// Get the REST API address.
    pub fn rest_addr(&self) -> SocketAddr {
        self.rest_addr
    }

    /// Get the REST API base URL.
    pub fn rest_url(&self) -> String {
        format!("http://{}", self.rest_addr)
    }

    /// Get the fleet services address (QUIC listener).
    pub fn fleet_addr(&self) -> Option<SocketAddr> {
        self.fleet_addr
    }

    /// Get the test ID.
    pub fn test_id(&self) -> &str {
        &self.test_id
    }

    /// Check if the access point is running.
    pub fn is_running(&self) -> bool {
        !self.stopped
    }

    /// Check if this is a mock handle (no real process).
    pub fn is_mock(&self) -> bool {
        self.child.is_none()
    }

    /// Stop the access point gracefully.
    pub async fn stop(&mut self) -> Result<()> {
        if self.stopped {
            return Ok(());
        }

        // Send shutdown signal if available
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }

        // Kill the process if it exists
        if let Some(ref mut child) = self.child {
            child.kill().await.context("Failed to kill access point process")?;
        }

        self.stopped = true;
        tracing::debug!("Stopped access point for test {}", self.test_id);
        Ok(())
    }

    /// Wait for the process to exit (if running).
    pub async fn wait(&mut self) -> Result<Option<ExitStatus>> {
        if let Some(ref mut child) = self.child {
            let status = child.wait().await.context("Failed to wait for access point")?;
            self.stopped = true;
            Ok(Some(status))
        } else {
            Ok(None)
        }
    }
}

impl Drop for AccessPointHandle {
    fn drop(&mut self) {
        if !self.stopped {
            if let Some(ref mut child) = self.child {
                // Attempt synchronous kill on drop
                // Note: This is best-effort; async cleanup should be done explicitly
                let _ = child.start_kill();
                tracing::debug!(
                    "Killed access point process on drop for test {}",
                    self.test_id
                );
            }
        }
    }
}

/// Handle for a running executor process.
///
/// Executors (`ah agent enroll`) register with the access point and
/// execute commands on behalf of the fleet.
#[derive(Debug)]
pub struct ExecutorHandle {
    /// Process handle (None if mock mode).
    child: Option<Child>,
    /// Executor name.
    name: String,
    /// Operating system.
    os: OperatingSystem,
    /// Local SSH port (for SSH-over-CONNECT).
    ssh_port: Option<u16>,
    /// Workspace directory.
    workspace: PathBuf,
    /// Whether the executor is the leader.
    is_leader: bool,
    /// Unique test ID for isolation.
    test_id: String,
    /// Whether the process has been stopped.
    stopped: bool,
}

impl ExecutorHandle {
    /// Create a new executor handle.
    pub fn new(
        child: Option<Child>,
        name: String,
        os: OperatingSystem,
        workspace: PathBuf,
        test_id: String,
    ) -> Self {
        Self {
            child,
            name,
            os,
            ssh_port: None,
            workspace,
            is_leader: false,
            test_id,
            stopped: false,
        }
    }

    /// Create a mock executor handle (no real process).
    pub fn mock(name: String, os: OperatingSystem, workspace: PathBuf, test_id: String) -> Self {
        Self::new(None, name, os, workspace, test_id)
    }

    /// Set the SSH port.
    pub fn with_ssh_port(mut self, port: u16) -> Self {
        self.ssh_port = Some(port);
        self
    }

    /// Mark this executor as the leader.
    pub fn as_leader(mut self) -> Self {
        self.is_leader = true;
        self
    }

    /// Get the executor name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Get the operating system.
    pub fn os(&self) -> OperatingSystem {
        self.os
    }

    /// Get the SSH port.
    pub fn ssh_port(&self) -> Option<u16> {
        self.ssh_port
    }

    /// Get the workspace directory.
    pub fn workspace(&self) -> &PathBuf {
        &self.workspace
    }

    /// Check if this executor is the leader.
    pub fn is_leader(&self) -> bool {
        self.is_leader
    }

    /// Get the test ID.
    pub fn test_id(&self) -> &str {
        &self.test_id
    }

    /// Check if the executor is running.
    pub fn is_running(&self) -> bool {
        !self.stopped
    }

    /// Check if this is a mock handle (no real process).
    pub fn is_mock(&self) -> bool {
        self.child.is_none()
    }

    /// Stop the executor.
    pub async fn stop(&mut self) -> Result<()> {
        if self.stopped {
            return Ok(());
        }

        if let Some(ref mut child) = self.child {
            child.kill().await.context("Failed to kill executor process")?;
        }

        self.stopped = true;
        tracing::debug!("Stopped executor '{}' for test {}", self.name, self.test_id);
        Ok(())
    }

    /// Wait for the process to exit (if running).
    pub async fn wait(&mut self) -> Result<Option<ExitStatus>> {
        if let Some(ref mut child) = self.child {
            let status = child.wait().await.context("Failed to wait for executor")?;
            self.stopped = true;
            Ok(Some(status))
        } else {
            Ok(None)
        }
    }
}

impl Drop for ExecutorHandle {
    fn drop(&mut self) {
        if !self.stopped {
            if let Some(ref mut child) = self.child {
                let _ = child.start_kill();
                tracing::debug!(
                    "Killed executor '{}' on drop for test {}",
                    self.name,
                    self.test_id
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr};

    #[test]
    fn test_access_point_handle_mock() {
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 8080);
        let handle = AccessPointHandle::mock(addr, "test-123".to_string());

        assert!(handle.is_mock());
        assert!(handle.is_running());
        assert_eq!(handle.rest_addr(), addr);
        assert_eq!(handle.rest_url(), "http://127.0.0.1:8080");
        assert_eq!(handle.test_id(), "test-123");
    }

    #[test]
    fn test_executor_handle_mock() {
        let workspace = PathBuf::from("/tmp/test");
        let handle = ExecutorHandle::mock(
            "linux-1".to_string(),
            OperatingSystem::Linux,
            workspace.clone(),
            "test-123".to_string(),
        )
        .with_ssh_port(2222)
        .as_leader();

        assert!(handle.is_mock());
        assert!(handle.is_running());
        assert_eq!(handle.name(), "linux-1");
        assert_eq!(handle.os(), OperatingSystem::Linux);
        assert_eq!(handle.ssh_port(), Some(2222));
        assert!(handle.is_leader());
        assert_eq!(handle.workspace(), &workspace);
    }
}
