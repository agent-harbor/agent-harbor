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

use std::sync::Arc;

use chrono::Utc;
use futures::future::join_all;
use tokio::sync::Semaphore;
use tracing::{debug, error, info, warn};

use crate::config::{FleetConfig, VmConfig};
use crate::error::Result;
use crate::result::{OrchestrationResult, StageEvent, StagePhase, VmResult, VmStatus};
use crate::stage::{OrchestrationStage, StageExecutor};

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
        let concurrency = config
            .fleet
            .effective_concurrency(config.vms.len());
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
            .with_message(&format!(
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
                                format!("Skipped due to previous failure"),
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
        StageEvent::new(stages.last().copied().unwrap_or(OrchestrationStage::Connect), StagePhase::Completed)
            .with_message(&format!(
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

    /// Execute custom stages.
    pub async fn execute_custom(
        &self,
        stages: Vec<OrchestrationStage>,
    ) -> Result<OrchestrationResult> {
        self.execute(stages).await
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
        let orchestrator = FleetOrchestratorBuilder::new(config)
            .with_concurrency(1)
            .build();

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
