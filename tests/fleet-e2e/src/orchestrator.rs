// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fleet test orchestrator for managing access point and executor lifecycle.
//!
//! The `FleetTestOrchestrator` is the primary entry point for fleet E2E tests,
//! managing the complete test lifecycle including:
//!
//! - Starting and stopping the access point
//! - Enrolling mock or real executors
//! - Managing temporary directories and isolation
//! - Coordinating Mutagen sync sessions (stub for now)
//! - Proper cleanup on drop (including panic scenarios)

use crate::config::{ExecutionMode, ExecutorConfig, FleetTestConfig};
use crate::handles::{AccessPointHandle, ExecutorHandle};
use crate::isolation::{
    MutagenProjectHandle, TempDirHandle, allocate_port, allocate_ports, create_temp_dir,
};
use crate::mock_executor::MockScenarioExecutor;
use ah_domain_types::OperatingSystem;
use ah_rest_server::{
    DeploymentMode, Server, ServerConfig, mock_dependencies::MockServerDependencies,
};
use anyhow::{Context, Result};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use tokio::sync::oneshot;

/// Fleet test orchestrator managing the complete test lifecycle.
///
/// The orchestrator handles:
/// - Access point startup and configuration
/// - Executor enrollment (mock, container, or VM)
/// - Resource isolation (ports, temp directories)
/// - Mutagen sync coordination (stub for now)
/// - Cleanup on drop
///
/// # Example
///
/// ```no_run
/// use fleet_e2e::{FleetTestOrchestrator, FleetTestConfig};
///
/// #[tokio::test]
/// async fn test_fleet_execution() {
///     let config = FleetTestConfig::mock();
///     let mut orchestrator = FleetTestOrchestrator::new(config)
///         .await
///         .expect("create orchestrator");
///
///     orchestrator.start_access_point().await.expect("start AP");
///     orchestrator.enroll_mock_executor("linux-1").await.expect("enroll");
///
///     // Test logic here...
///
///     // Cleanup happens automatically on drop
/// }
/// ```
pub struct FleetTestOrchestrator {
    /// Test configuration.
    config: FleetTestConfig,
    /// Access point handle (if started).
    access_point: Option<AccessPointHandle>,
    /// Enrolled executors.
    executors: Vec<ExecutorHandle>,
    /// Mock executors by name.
    mock_executors: HashMap<String, MockScenarioExecutor>,
    /// Mutagen project handle (stub for now).
    mutagen: Option<MutagenProjectHandle>,
    /// Temporary directories for cleanup (for future use).
    #[allow(dead_code)]
    temp_dirs: Vec<TempDirHandle>,
    /// Workspace directory.
    workspace_dir: TempDirHandle,
    /// Test ID for isolation.
    test_id: String,
    /// Allocated ports.
    allocated_ports: Vec<u16>,
    /// Whether cleanup should be skipped (for debugging).
    skip_cleanup: bool,
    /// Server task handle.
    server_handle: Option<tokio::task::JoinHandle<()>>,
}

impl FleetTestOrchestrator {
    /// Create a new orchestrator with the given configuration.
    pub async fn new(mut config: FleetTestConfig) -> Result<Self> {
        // Generate test ID if not set
        let test_id = config.ensure_test_id().to_string();

        // Create workspace directory
        let workspace_dir = create_temp_dir(format!("workspace-{}", &test_id[..8]))?;

        tracing::info!(
            "Created FleetTestOrchestrator for test {} (mode: {})",
            test_id,
            config.mode
        );

        Ok(Self {
            config,
            access_point: None,
            executors: Vec::new(),
            mock_executors: HashMap::new(),
            mutagen: None,
            temp_dirs: Vec::new(),
            workspace_dir,
            test_id,
            allocated_ports: Vec::new(),
            skip_cleanup: false,
            server_handle: None,
        })
    }

    /// Get the test ID.
    pub fn test_id(&self) -> &str {
        &self.test_id
    }

    /// Get the configuration.
    pub fn config(&self) -> &FleetTestConfig {
        &self.config
    }

    /// Get the workspace directory path.
    pub fn workspace_path(&self) -> &std::path::Path {
        self.workspace_dir.path()
    }

    /// Check if the access point is running.
    pub fn is_access_point_running(&self) -> bool {
        self.access_point.as_ref().map(|ap| ap.is_running()).unwrap_or(false)
    }

    /// Get the access point handle.
    pub fn access_point(&self) -> Option<&AccessPointHandle> {
        self.access_point.as_ref()
    }

    /// Get the list of enrolled executors.
    pub fn executors(&self) -> &[ExecutorHandle] {
        &self.executors
    }

    /// Get an executor by name.
    pub fn executor(&self, name: &str) -> Option<&ExecutorHandle> {
        self.executors.iter().find(|e| e.name() == name)
    }

    /// Start the access point (mock or real depending on mode).
    pub async fn start_access_point(&mut self) -> Result<&AccessPointHandle> {
        if self.access_point.is_some() {
            anyhow::bail!("Access point already started");
        }

        match self.config.mode {
            ExecutionMode::Mock => self.start_mock_access_point().await,
            ExecutionMode::Container => self.start_container_access_point().await,
            ExecutionMode::Vm => self.start_vm_access_point().await,
        }
    }

    /// Start a mock access point using the REST server's mock dependencies.
    async fn start_mock_access_point(&mut self) -> Result<&AccessPointHandle> {
        // Allocate port
        let rest_port = if let Some(port) = self.config.ports.rest_port {
            port
        } else {
            let port = allocate_port().await?;
            self.allocated_ports.push(port);
            port
        };

        let rest_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), rest_port);

        // Create server config
        let server_config = ServerConfig {
            bind_addr: rest_addr,
            deployment_mode: DeploymentMode::SingleUser,
            enable_cors: true,
            ..Default::default()
        };

        // Create mock dependencies
        let deps = MockServerDependencies::new(server_config.clone())
            .await
            .context("Failed to create mock server dependencies")?;

        // Create server
        let server = Server::with_state(server_config, deps.into_state())
            .await
            .context("Failed to create mock REST server")?;

        // Create shutdown channel
        let (shutdown_tx, _shutdown_rx) = oneshot::channel::<()>();

        // Spawn server task
        let server_handle = tokio::spawn(async move {
            if let Err(e) = server.run().await {
                tracing::error!("Mock server error: {}", e);
            }
        });
        self.server_handle = Some(server_handle);

        // Wait for server to be ready
        self.wait_for_health(&format!("http://{}", rest_addr)).await?;

        // Create handle
        let handle =
            AccessPointHandle::mock(rest_addr, self.test_id.clone()).with_shutdown_tx(shutdown_tx);

        self.access_point = Some(handle);

        tracing::info!(
            "Started mock access point at {} for test {}",
            rest_addr,
            self.test_id
        );

        Ok(self.access_point.as_ref().unwrap())
    }

    /// Wait for the health endpoint to respond.
    async fn wait_for_health(&self, base_url: &str) -> Result<()> {
        let client = reqwest::Client::new();
        let health_url = format!("{}/api/v1/healthz", base_url);
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);

        loop {
            if let Ok(response) = client.get(&health_url).send().await {
                if response.status().is_success() {
                    return Ok(());
                }
            }

            if tokio::time::Instant::now() > deadline {
                anyhow::bail!(
                    "Access point did not become healthy at {} within timeout",
                    health_url
                );
            }

            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    }

    /// Start a container-based access point (stub for now).
    async fn start_container_access_point(&mut self) -> Result<&AccessPointHandle> {
        // TODO: Implement container mode in future milestone
        anyhow::bail!(
            "Container mode not yet implemented. Use mock mode or set AH_CONTAINER_TESTS=1 with container harness."
        );
    }

    /// Start a VM-based access point (stub for now).
    async fn start_vm_access_point(&mut self) -> Result<&AccessPointHandle> {
        // TODO: Implement VM mode in future milestone
        anyhow::bail!(
            "VM mode not yet implemented. Use mock mode or set AH_FLEET_VM_E2E_TESTS=1 with VM harness."
        );
    }

    /// Enroll a mock executor with the given name.
    pub async fn enroll_mock_executor(
        &mut self,
        name: impl Into<String>,
    ) -> Result<&ExecutorHandle> {
        let name = name.into();
        self.enroll_mock_executor_with_config(ExecutorConfig::linux(&name)).await
    }

    /// Enroll a mock executor with custom configuration.
    pub async fn enroll_mock_executor_with_config(
        &mut self,
        config: ExecutorConfig,
    ) -> Result<&ExecutorHandle> {
        if self.access_point.is_none() {
            anyhow::bail!("Access point must be started before enrolling executors");
        }

        // Create executor workspace
        let executor_workspace = self.workspace_dir.create_subdir(&config.name)?;

        // Allocate SSH port if needed
        let ssh_port = if let Some(port) = config.ssh_port {
            port
        } else {
            let port = allocate_port().await?;
            self.allocated_ports.push(port);
            port
        };

        // Create mock executor for this host
        let mock_executor = MockScenarioExecutor::new();
        self.mock_executors.insert(config.name.clone(), mock_executor);

        // Create executor handle
        let mut handle = ExecutorHandle::mock(
            config.name.clone(),
            config.os,
            executor_workspace,
            self.test_id.clone(),
        )
        .with_ssh_port(ssh_port);

        if config.is_leader {
            handle = handle.as_leader();
        }

        self.executors.push(handle);

        tracing::info!(
            "Enrolled mock executor '{}' ({:?}) for test {}",
            config.name,
            config.os,
            self.test_id
        );

        Ok(self.executors.last().unwrap())
    }

    /// Enroll multiple mock executors with default configurations.
    pub async fn enroll_mock_executors(
        &mut self,
        count: usize,
        os: OperatingSystem,
    ) -> Result<Vec<&ExecutorHandle>> {
        let os_prefix = match os {
            OperatingSystem::Linux => "linux",
            OperatingSystem::Macos => "macos",
            OperatingSystem::Windows => "windows",
        };

        for i in 0..count {
            let config = ExecutorConfig::new(format!("{}-{}", os_prefix, i + 1), os);
            self.enroll_mock_executor_with_config(config).await?;
        }

        // Return references to the newly enrolled executors
        Ok(self.executors.iter().rev().take(count).collect())
    }

    /// Get the mock scenario executor for a host.
    pub fn mock_executor(&self, name: &str) -> Option<&MockScenarioExecutor> {
        self.mock_executors.get(name)
    }

    /// Get mutable access to a mock scenario executor.
    pub fn mock_executor_mut(&mut self, name: &str) -> Option<&mut MockScenarioExecutor> {
        self.mock_executors.get_mut(name)
    }

    /// Create a Mutagen project (stub for now).
    pub fn create_mutagen_project(&mut self) -> Result<&MutagenProjectHandle> {
        let project_id = format!("fleet-e2e-{}", &self.test_id[..8]);
        let project_dir = self.workspace_dir.create_subdir("mutagen")?;

        let handle = MutagenProjectHandle::stub(project_id, project_dir);
        self.mutagen = Some(handle);

        tracing::debug!("Created Mutagen project stub for test {}", self.test_id);

        Ok(self.mutagen.as_ref().unwrap())
    }

    /// Stop the access point.
    pub async fn stop_access_point(&mut self) -> Result<()> {
        if let Some(ref mut ap) = self.access_point {
            ap.stop().await?;
        }

        // Abort the server task if it exists
        if let Some(handle) = self.server_handle.take() {
            handle.abort();
        }

        tracing::debug!("Stopped access point for test {}", self.test_id);
        Ok(())
    }

    /// Stop all executors.
    pub async fn stop_executors(&mut self) -> Result<()> {
        for executor in &mut self.executors {
            executor.stop().await?;
        }
        tracing::debug!("Stopped all executors for test {}", self.test_id);
        Ok(())
    }

    /// Clean up all resources.
    pub async fn cleanup(&mut self) -> Result<()> {
        if self.skip_cleanup {
            tracing::info!("Skipping cleanup for test {} (debug mode)", self.test_id);
            return Ok(());
        }

        // Stop all executors
        self.stop_executors().await?;

        // Stop access point
        self.stop_access_point().await?;

        // Clear mock executors
        self.mock_executors.clear();

        // Temp directories are cleaned up automatically on drop

        tracing::info!("Cleaned up resources for test {}", self.test_id);
        Ok(())
    }

    /// Mark this orchestrator to skip cleanup on drop (for debugging).
    pub fn preserve_on_failure(mut self) -> Self {
        self.skip_cleanup = self.config.preserve_on_failure;
        self
    }

    /// Get the REST API base URL for the access point.
    pub fn rest_url(&self) -> Option<String> {
        self.access_point.as_ref().map(|ap| ap.rest_url())
    }

    /// Allocate additional ports for test use.
    pub async fn allocate_ports(&mut self, count: usize) -> Result<Vec<u16>> {
        let ports = allocate_ports(count).await?;
        self.allocated_ports.extend(&ports);
        Ok(ports)
    }
}

impl Drop for FleetTestOrchestrator {
    fn drop(&mut self) {
        if self.skip_cleanup {
            tracing::info!(
                "Skipping automatic cleanup for test {} (preserve_on_failure=true)",
                self.test_id
            );
            return;
        }

        // Stop server task if it exists (this is sync-safe)
        if let Some(handle) = self.server_handle.take() {
            handle.abort();
        }

        // Note: AccessPointHandle and ExecutorHandle have their own Drop
        // implementations that call start_kill() on the child processes.
        // We don't need to call the async stop() methods here.
        // The handles will clean up their processes when they are dropped.

        tracing::debug!(
            "FleetTestOrchestrator dropped, cleaned up resources for test {}",
            self.test_id
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serial_test::serial;

    #[tokio::test]
    async fn test_orchestrator_creation() {
        let config = FleetTestConfig::mock();
        let orchestrator = FleetTestOrchestrator::new(config).await.expect("create orchestrator");

        assert!(!orchestrator.test_id().is_empty());
        assert!(orchestrator.workspace_path().exists());
        assert!(!orchestrator.is_access_point_running());
    }

    #[tokio::test]
    #[serial(fleet_e2e_lib)]
    async fn test_orchestrator_start_stop_access_point() {
        let config = FleetTestConfig::mock();
        let mut orchestrator =
            FleetTestOrchestrator::new(config).await.expect("create orchestrator");

        // Start access point
        let ap = orchestrator.start_access_point().await.expect("start AP");
        assert!(ap.is_running());
        assert!(orchestrator.is_access_point_running());

        // Stop access point
        orchestrator.stop_access_point().await.expect("stop AP");
        assert!(!orchestrator.is_access_point_running());
    }

    #[tokio::test]
    #[serial(fleet_e2e_lib)]
    async fn test_orchestrator_enroll_mock_executor() {
        let config = FleetTestConfig::mock();
        let mut orchestrator =
            FleetTestOrchestrator::new(config).await.expect("create orchestrator");

        orchestrator.start_access_point().await.expect("start AP");

        // Enroll executor
        let executor = orchestrator.enroll_mock_executor("linux-1").await.expect("enroll");

        assert_eq!(executor.name(), "linux-1");
        assert_eq!(executor.os(), OperatingSystem::Linux);
        assert!(executor.ssh_port().is_some());

        // Verify executor is tracked
        assert_eq!(orchestrator.executors().len(), 1);
        assert!(orchestrator.executor("linux-1").is_some());
    }

    #[tokio::test]
    #[serial(fleet_e2e_lib)]
    async fn test_orchestrator_enroll_multiple_executors() {
        let config = FleetTestConfig::mock();
        let mut orchestrator =
            FleetTestOrchestrator::new(config).await.expect("create orchestrator");

        orchestrator.start_access_point().await.expect("start AP");

        // Enroll multiple executors
        orchestrator
            .enroll_mock_executors(2, OperatingSystem::Linux)
            .await
            .expect("enroll linux");

        orchestrator
            .enroll_mock_executor_with_config(ExecutorConfig::macos("macos-1"))
            .await
            .expect("enroll macos");

        assert_eq!(orchestrator.executors().len(), 3);
        assert!(orchestrator.executor("linux-1").is_some());
        assert!(orchestrator.executor("linux-2").is_some());
        assert!(orchestrator.executor("macos-1").is_some());
    }

    #[tokio::test]
    #[serial(fleet_e2e_lib)]
    async fn test_orchestrator_cleanup_on_drop() {
        let config = FleetTestConfig::mock();
        let mut orchestrator =
            FleetTestOrchestrator::new(config).await.expect("create orchestrator");

        orchestrator.start_access_point().await.expect("start AP");
        orchestrator.enroll_mock_executor("linux-1").await.expect("enroll");

        let test_id = orchestrator.test_id().to_string();

        // Drop the orchestrator
        drop(orchestrator);

        // Orchestrator should have cleaned up (we can't easily verify this,
        // but at least the drop shouldn't panic)
        tracing::info!("Orchestrator for test {} dropped successfully", test_id);
    }

    #[tokio::test]
    #[serial(fleet_e2e_lib)]
    async fn test_orchestrator_rest_url() {
        let config = FleetTestConfig::mock();
        let mut orchestrator =
            FleetTestOrchestrator::new(config).await.expect("create orchestrator");

        assert!(orchestrator.rest_url().is_none());

        orchestrator.start_access_point().await.expect("start AP");

        let url = orchestrator.rest_url().expect("should have URL");
        assert!(url.starts_with("http://"));
    }
}
