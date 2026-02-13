// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fleet orchestrator for coordinating multi-VM operations.
//!
//! This module provides the [`FleetOrchestrator`] struct that coordinates
//! orchestration across multiple VMs with configurable concurrency.
//!
//! # Architecture
//!
//! ```text
//! ┌─────────────────────────────────────────────────────────────────────┐
//! │                     FleetOrchestrator                                │
//! │                                                                     │
//! │  FleetConfig ──► StageExecutor[] ──► VmResult[]                    │
//! │       │               │                  │                          │
//! │       ▼               ▼                  ▼                          │
//! │   VmConfig[]    tokio::spawn()    OrchestrationResult               │
//! │                 (with semaphore)                                    │
//! └─────────────────────────────────────────────────────────────────────┘
//! ```
//!
//! # Concurrency Control
//!
//! The orchestrator uses a semaphore to limit the number of VMs being
//! processed simultaneously. This prevents overwhelming the local machine
//! with too many concurrent SSH connections.
//!
//! # Failure Isolation
//!
//! A failure on one VM does not block others. Each VM runs through its
//! stages independently, and results are collected and aggregated at the end.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use futures::future::join_all;
use tokio::sync::Semaphore;
use tracing::{debug, error, info, warn};

use crate::config::{FleetConfig, VmConfig};
use crate::error::Result;
use crate::result::{OrchestrationResult, StageEvent, StagePhase, VmResult, VmStatus};
use crate::selector::TestSelector;
use crate::stage::{OrchestrationStage, StageExecutor};
use crate::test_runner::{FleetTestResult, HostTestResult};

use ah_remote_exec::{RemoteExecutor, RemoteHost, SshConfig, SshRemoteExecutor};

/// Fleet orchestrator for multi-VM operations.
///
/// The orchestrator manages execution of stages across multiple VMs
/// with configurable concurrency limits.
pub struct FleetOrchestrator {
    /// Fleet configuration.
    config: FleetConfig,

    /// Concurrency semaphore.
    semaphore: Arc<Semaphore>,
}

impl FleetOrchestrator {
    /// Create a new fleet orchestrator from configuration.
    pub fn new(config: FleetConfig) -> Self {
        let concurrency = config.fleet.effective_concurrency(config.vms.len());
        let semaphore = Arc::new(Semaphore::new(concurrency));

        info!(
            "Created fleet orchestrator for '{}' with {} VMs, concurrency limit: {}",
            config.fleet.name,
            config.vms.len(),
            concurrency
        );

        Self { config, semaphore }
    }

    /// Get the fleet configuration.
    pub fn config(&self) -> &FleetConfig {
        &self.config
    }

    /// Get the list of VMs.
    pub fn vms(&self) -> &[VmConfig] {
        &self.config.vms
    }

    /// Get the fleet name.
    pub fn fleet_name(&self) -> &str {
        &self.config.fleet.name
    }

    /// Execute stages on all VMs in parallel with concurrency control.
    ///
    /// # Arguments
    ///
    /// * `stages` - The stages to execute on each VM.
    ///
    /// # Returns
    ///
    /// An `OrchestrationResult` containing the outcome for each VM.
    pub async fn execute(&self, stages: Vec<OrchestrationStage>) -> Result<OrchestrationResult> {
        let started_at = Utc::now();
        let mut result = OrchestrationResult::new(&self.config.fleet.name, started_at);

        if self.config.vms.is_empty() {
            warn!("No VMs configured, nothing to orchestrate");
            result.finalize();
            return Ok(result.with_stages(stages));
        }

        info!(
            "Starting orchestration of {} VMs with stages: {:?}",
            self.config.vms.len(),
            stages.iter().map(|s| s.display_name()).collect::<Vec<_>>()
        );

        // Emit orchestration start event
        StageEvent::new(stages[0], StagePhase::Starting)
            .with_message(format!(
                "Starting orchestration of {} VMs",
                self.config.vms.len()
            ))
            .emit();

        // Create tasks for each VM
        let tasks: Vec<_> = self
            .config
            .vms
            .iter()
            .map(|vm| {
                let vm_config = vm.clone();
                let settings = self.config.fleet.clone();
                let stages_clone = stages.clone();
                let semaphore = Arc::clone(&self.semaphore);
                let ssh_public_key = self.config.fleet.ssh_public_key.clone();

                tokio::spawn(async move {
                    // Acquire semaphore permit
                    let _permit = semaphore.acquire().await.expect("semaphore closed");

                    debug!("Starting stages for VM: {}", vm_config.name);

                    let mut vm_result = VmResult::new(&vm_config.name, vm_config.os);

                    // Create stage executor for this VM
                    let mut executor = StageExecutor::new(vm_config.clone(), settings);

                    if let Some(ref key) = ssh_public_key {
                        executor = executor.with_ssh_public_key(key);
                    }

                    // Execute each stage
                    for stage in stages_clone {
                        // Skip remaining stages if a previous stage failed
                        // (except for Connect which should always run)
                        if vm_result.is_failure() && stage != OrchestrationStage::Connect {
                            let skipped = crate::result::StageResult::skipped(
                                &vm_config.name,
                                stage,
                                "Skipped due to previous failure".to_string(),
                            );
                            vm_result.add_stage(skipped);
                            continue;
                        }

                        let stage_result = executor.execute_stage(stage).await;
                        vm_result.add_stage(stage_result);
                    }

                    // Update final status
                    if !vm_result.is_failure() {
                        vm_result.status = VmStatus::Success;
                    }

                    debug!(
                        "Completed stages for VM: {} (success: {})",
                        vm_config.name,
                        vm_result.is_success()
                    );

                    vm_result
                })
            })
            .collect();

        // Wait for all tasks to complete
        let vm_results = join_all(tasks).await;

        // Collect results
        for task_result in vm_results {
            match task_result {
                Ok(vm_result) => {
                    result.add_vm_result(vm_result);
                }
                Err(e) => {
                    error!("Task panicked: {:?}", e);
                    // Create a failed result for the panicked task
                    // Note: We can't easily identify which VM panicked without additional tracking
                }
            }
        }

        result.finalize();

        // Emit completion event
        StageEvent::new(
            stages.last().copied().unwrap_or(OrchestrationStage::Connect),
            StagePhase::Completed,
        )
        .with_message(format!(
            "Orchestration completed: {} succeeded, {} failed",
            result.success_count, result.failure_count
        ))
        .emit();

        info!(
            "Orchestration completed: {} VMs succeeded, {} VMs failed, total time: {:?}",
            result.success_count, result.failure_count, result.total_duration
        );

        Ok(result.with_stages(stages))
    }

    /// Execute a full orchestration (all stages).
    pub async fn execute_full(&self) -> Result<OrchestrationResult> {
        self.execute(OrchestrationStage::full_stages()).await
    }

    /// Execute setup stages (connect + provision).
    pub async fn execute_setup(&self) -> Result<OrchestrationResult> {
        self.execute(OrchestrationStage::setup_stages()).await
    }

    /// Execute sync stages (connect + sync).
    pub async fn execute_sync(&self) -> Result<OrchestrationResult> {
        self.execute(OrchestrationStage::sync_stages()).await
    }

    /// Execute build stages (connect + sync + build).
    pub async fn execute_build(&self) -> Result<OrchestrationResult> {
        self.execute(OrchestrationStage::build_stages()).await
    }

    /// Execute verify stages (connect only).
    pub async fn execute_verify(&self) -> Result<OrchestrationResult> {
        self.execute(OrchestrationStage::verify_stages()).await
    }

    /// Execute enroll stages (connect + provision + enroll).
    ///
    /// This is typically run once per VM to set up the follower binding.
    /// After successful enrollment, the VMs can be used for execution via
    /// `ah-fleetctl`.
    pub async fn execute_enroll(&self) -> Result<OrchestrationResult> {
        self.execute(OrchestrationStage::enroll_stages()).await
    }

    /// Execute custom stages.
    pub async fn execute_custom(
        &self,
        stages: Vec<OrchestrationStage>,
    ) -> Result<OrchestrationResult> {
        self.execute(stages).await
    }

    /// Run tests on selected VMs in the fleet.
    ///
    /// This method executes a test command on VMs matching the given selector,
    /// collects results from each VM, and aggregates them into a single result.
    ///
    /// # Arguments
    ///
    /// * `selector` - Specifies which VMs to run tests on (all, by host, by tag).
    /// * `command` - The test command to execute (e.g., "cargo test").
    /// * `timeout` - Maximum time to wait for the test command on each VM.
    /// * `results_dir` - Optional directory to store log files.
    ///
    /// # Returns
    ///
    /// A `FleetTestResult` containing:
    /// - Per-host results with exit codes, log paths, and durations
    /// - Aggregate exit code (non-zero if any host fails)
    /// - Total duration and host counts
    ///
    /// # Example
    ///
    /// ```ignore
    /// use ah_fleet_orchestrator::{FleetOrchestrator, TestSelector};
    /// use std::time::Duration;
    ///
    /// let result = orchestrator.run_tests(
    ///     TestSelector::all(),
    ///     "cargo test",
    ///     Duration::from_secs(300),
    ///     Some("/tmp/results".into()),
    /// ).await?;
    ///
    /// if result.is_success() {
    ///     println!("All tests passed!");
    /// }
    /// ```
    pub async fn run_tests(
        &self,
        selector: TestSelector,
        command: &str,
        timeout: Duration,
        results_dir: Option<PathBuf>,
    ) -> Result<FleetTestResult> {
        let started_at = Utc::now();
        let mut fleet_result = FleetTestResult::new(command, started_at);

        // Select VMs based on the selector
        let selected_vms = selector.select(&self.config.vms);

        if selected_vms.is_empty() {
            warn!(
                "No VMs selected for test execution (selector: {})",
                selector.description()
            );
            fleet_result.finalize();
            return Ok(fleet_result);
        }

        info!(
            "Running tests on {} VMs: {:?}",
            selected_vms.len(),
            selected_vms.iter().map(|v| &v.name).collect::<Vec<_>>()
        );

        // Create results directory if specified
        let results_base = if let Some(ref dir) = results_dir {
            let timestamp = started_at.format("%Y%m%d-%H%M%S").to_string();
            let base = dir.join(&timestamp);
            if let Err(e) = std::fs::create_dir_all(&base) {
                warn!("Failed to create results directory {:?}: {}", base, e);
            }
            Some(base)
        } else {
            None
        };

        // Create tasks for each selected VM
        let tasks: Vec<_> = selected_vms
            .into_iter()
            .map(|vm| {
                let vm_config = vm.clone();
                let _settings = self.config.fleet.clone(); // Reserved for future timeout configuration
                let semaphore = Arc::clone(&self.semaphore);
                let cmd = command.to_string();
                let vm_results_dir = results_base.as_ref().map(|b| b.join(&vm_config.name));

                tokio::spawn(async move {
                    // Acquire semaphore permit
                    let _permit = semaphore.acquire().await.expect("semaphore closed");

                    let test_started_at = Utc::now();
                    let start = std::time::Instant::now();

                    debug!("Starting test on VM: {}", vm_config.name);

                    // Create results directory for this VM if needed
                    if let Some(ref dir) = vm_results_dir {
                        if let Err(e) = std::fs::create_dir_all(dir) {
                            warn!("Failed to create VM results directory {:?}: {}", dir, e);
                        }
                    }

                    // Create SSH executor
                    let host = create_remote_host(&vm_config);
                    let config = SshConfig::for_testing();

                    let executor = match SshRemoteExecutor::new(host, config).await {
                        Ok(e) => e,
                        Err(e) => {
                            let duration = start.elapsed();
                            warn!(
                                "Failed to create SSH executor for {}: {}",
                                vm_config.name, e
                            );
                            return HostTestResult::execution_error(
                                &vm_config.name,
                                vm_config.os,
                                format!("SSH connection failed: {}", e),
                                duration,
                                test_started_at,
                            );
                        }
                    };

                    // Execute the test command
                    match executor.exec(&cmd, timeout).await {
                        Ok(output) => {
                            let duration = start.elapsed();
                            info!(
                                "Test on {} completed: exit_code={}, duration={:?}",
                                vm_config.name, output.exit_code, duration
                            );

                            let mut result = HostTestResult::new(
                                &vm_config.name,
                                vm_config.os,
                                output.exit_code,
                                duration,
                                test_started_at,
                            )
                            .with_stdout(truncate_output(&output.stdout, 10000))
                            .with_stderr(truncate_output(&output.stderr, 10000));

                            // Write log files if results directory is available
                            if let Some(ref dir) = vm_results_dir {
                                let stdout_path = dir.join("stdout.log");
                                let stderr_path = dir.join("stderr.log");

                                if let Err(e) = std::fs::write(&stdout_path, &output.stdout) {
                                    warn!("Failed to write stdout log: {}", e);
                                } else {
                                    result = result.with_stdout_log(stdout_path);
                                }

                                if let Err(e) = std::fs::write(&stderr_path, &output.stderr) {
                                    warn!("Failed to write stderr log: {}", e);
                                } else {
                                    result = result.with_stderr_log(stderr_path);
                                }
                            }

                            result
                        }
                        Err(e) => {
                            let duration = start.elapsed();
                            warn!("Test execution failed on {}: {}", vm_config.name, e);
                            HostTestResult::execution_error(
                                &vm_config.name,
                                vm_config.os,
                                format!("Test execution failed: {}", e),
                                duration,
                                test_started_at,
                            )
                        }
                    }
                })
            })
            .collect();

        // Wait for all tasks to complete
        let host_results = join_all(tasks).await;

        // Collect results
        for task_result in host_results {
            match task_result {
                Ok(host_result) => {
                    fleet_result.add_result(host_result);
                }
                Err(e) => {
                    error!("Test task panicked: {:?}", e);
                    // We can't easily identify which VM panicked, so we just log it
                }
            }
        }

        fleet_result.finalize();

        if let Some(ref dir) = results_base {
            fleet_result = fleet_result.with_results_dir(dir);
        }

        info!(
            "Test run completed: {} passed, {} failed, total time: {:?}",
            fleet_result.success_count, fleet_result.failure_count, fleet_result.total_duration
        );

        Ok(fleet_result)
    }
}

/// Create a RemoteHost from VmConfig.
///
/// This is a helper function to convert the orchestrator's VM configuration
/// into the remote executor's host representation.
fn create_remote_host(vm_config: &VmConfig) -> RemoteHost {
    let mut host = match vm_config.effective_auth() {
        ah_remote_exec::AuthMethod::KeyFile { path } => {
            RemoteHost::with_key_file(&vm_config.hostname, &vm_config.username, path, vm_config.os)
        }
        ah_remote_exec::AuthMethod::Password { password } => RemoteHost::with_password(
            &vm_config.hostname,
            &vm_config.username,
            password,
            vm_config.os,
        ),
        ah_remote_exec::AuthMethod::Agent => {
            RemoteHost::with_agent(&vm_config.hostname, &vm_config.username, vm_config.os)
        }
    };

    host.port = vm_config.port;
    host.tags = vm_config.domain_tags();
    host
}

/// Truncate output to a maximum length for in-memory storage.
///
/// This keeps the last N characters of the output to preserve
/// the most relevant (usually most recent) information.
fn truncate_output(output: &str, max_len: usize) -> String {
    if output.len() <= max_len {
        output.to_string()
    } else {
        // Keep the last max_len characters
        let truncated: String =
            output.chars().rev().take(max_len).collect::<String>().chars().rev().collect();
        format!("...[truncated]...\n{}", truncated)
    }
}

impl std::fmt::Debug for FleetOrchestrator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FleetOrchestrator")
            .field("fleet_name", &self.config.fleet.name)
            .field("vm_count", &self.config.vms.len())
            .field("concurrency", &self.config.fleet.concurrency)
            .finish()
    }
}

/// Builder for FleetOrchestrator with additional configuration options.
pub struct FleetOrchestratorBuilder {
    config: FleetConfig,
    concurrency_override: Option<usize>,
}

impl FleetOrchestratorBuilder {
    /// Create a new builder from a fleet configuration.
    pub fn new(config: FleetConfig) -> Self {
        Self {
            config,
            concurrency_override: None,
        }
    }

    /// Override the concurrency limit.
    pub fn with_concurrency(mut self, concurrency: usize) -> Self {
        self.concurrency_override = Some(concurrency);
        self
    }

    /// Build the orchestrator.
    pub fn build(mut self) -> FleetOrchestrator {
        if let Some(concurrency) = self.concurrency_override {
            self.config.fleet.concurrency = concurrency;
        }
        FleetOrchestrator::new(self.config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn create_test_config() -> FleetConfig {
        let config_str = r#"
[fleet]
name = "test-fleet"
concurrency = 2

[[vms]]
name = "linux-vm"
hostname = "192.168.1.100"
username = "user"
os = "linux"
workspace = "/workspace"

[[vms]]
name = "macos-vm"
hostname = "192.168.1.101"
username = "user"
os = "macos"
workspace = "/workspace"

[[vms]]
name = "windows-vm"
hostname = "192.168.1.102"
username = "admin"
os = "windows"
workspace = "C:\\workspace"
"#;
        toml::from_str(config_str).unwrap()
    }

    #[test]
    fn test_orchestrator_creation() {
        let config = create_test_config();
        let orchestrator = FleetOrchestrator::new(config);

        assert_eq!(orchestrator.fleet_name(), "test-fleet");
        assert_eq!(orchestrator.vms().len(), 3);
    }

    #[test]
    fn test_orchestrator_builder() {
        let config = create_test_config();
        let orchestrator = FleetOrchestratorBuilder::new(config).with_concurrency(1).build();

        assert_eq!(orchestrator.config.fleet.concurrency, 1);
    }

    #[test]
    fn test_orchestrator_debug() {
        let config = create_test_config();
        let orchestrator = FleetOrchestrator::new(config);

        let debug_str = format!("{:?}", orchestrator);
        assert!(debug_str.contains("test-fleet"));
        assert!(debug_str.contains("3"));
    }

    #[tokio::test]
    async fn test_empty_fleet() {
        let config_str = r#"
[fleet]
name = "empty-fleet"
"#;
        let mut config: FleetConfig = toml::from_str(config_str).unwrap();
        config.vms = vec![]; // Manually empty to skip validation

        let orchestrator = FleetOrchestrator::new(config);
        let result = orchestrator.execute(vec![OrchestrationStage::Connect]).await.unwrap();

        assert!(result.success);
        assert_eq!(result.vm_results.len(), 0);
    }
}
