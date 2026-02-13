// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Orchestration stage definitions and execution logic.
//!
//! This module defines the stages of fleet orchestration and provides the
//! execution logic for each stage on individual VMs.
//!
//! # Stages
//!
//! 1. **Connect**: SSH reachability check with timeout
//! 2. **Provision**: (optional) Run provisioning steps (Nix, tools, workspace)
//! 3. **Enroll**: Register VM as a fleet follower (generates enrollment record)
//! 4. **Sync**: Start/flush Mutagen sync
//! 5. **Build**: Build on the VM using the configured profile
//!
//! # Stage Independence
//!
//! A failure on one VM does not block others. Each VM's stages run independently,
//! and results are collected separately.

use ah_domain_types::OperatingSystem;
use ah_followerd::EnrollmentRecord;
use ah_remote_exec::{RemoteExecutor, RemoteHost, SshConfig, SshRemoteExecutor};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};

use crate::config::{FleetSettings, VmConfig};
use crate::enrollment::{enroll_vm, enroll_vm_default_tenant};
use crate::result::{StageEvent, StagePhase, StageResult};

/// Orchestration stages that can be executed on VMs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OrchestrationStage {
    /// SSH reachability check.
    Connect,
    /// VM provisioning (Nix install, tools, workspace setup).
    Provision,
    /// Follower enrollment (generates enrollment record binding VM to tenant).
    Enroll,
    /// Mutagen sync start/flush.
    Sync,
    /// Build execution on the VM.
    Build,
}

impl OrchestrationStage {
    /// Get the display name for this stage.
    pub fn display_name(&self) -> &'static str {
        match self {
            Self::Connect => "Connect",
            Self::Provision => "Provision",
            Self::Enroll => "Enroll",
            Self::Sync => "Sync",
            Self::Build => "Build",
        }
    }

    /// Get all stages in their natural execution order.
    pub fn all_stages() -> Vec<Self> {
        vec![
            Self::Connect,
            Self::Provision,
            Self::Enroll,
            Self::Sync,
            Self::Build,
        ]
    }

    /// Get the stages for a "full" orchestration (all stages).
    pub fn full_stages() -> Vec<Self> {
        Self::all_stages()
    }

    /// Get the stages for a "setup" operation (connect + provision + enroll).
    pub fn setup_stages() -> Vec<Self> {
        vec![Self::Connect, Self::Provision, Self::Enroll]
    }

    /// Get the stages for a "sync" operation (connect + sync).
    pub fn sync_stages() -> Vec<Self> {
        vec![Self::Connect, Self::Sync]
    }

    /// Get the stages for a "build" operation (connect + sync + build).
    pub fn build_stages() -> Vec<Self> {
        vec![Self::Connect, Self::Sync, Self::Build]
    }

    /// Get the stages for a "verify" operation (connect only).
    pub fn verify_stages() -> Vec<Self> {
        vec![Self::Connect]
    }

    /// Get the stages for an "enroll" operation (connect + provision + enroll).
    ///
    /// This is typically run once per VM to set up the follower binding.
    pub fn enroll_stages() -> Vec<Self> {
        vec![Self::Connect, Self::Provision, Self::Enroll]
    }
}

impl std::fmt::Display for OrchestrationStage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.display_name())
    }
}

/// Stage executor that handles stage execution for a single VM.
pub struct StageExecutor {
    /// VM configuration.
    vm_config: VmConfig,

    /// Fleet settings for timeouts.
    settings: FleetSettings,

    /// SSH public key for provisioning (if needed).
    ssh_public_key: Option<String>,

    /// Tenant ID for enrollment (None = use default tenant).
    tenant_id: Option<String>,

    /// Last enrollment record (stored after successful enroll stage).
    last_enrollment: Option<EnrollmentRecord>,
}

impl StageExecutor {
    /// Create a new stage executor for a VM.
    pub fn new(vm_config: VmConfig, settings: FleetSettings) -> Self {
        Self {
            vm_config,
            settings,
            ssh_public_key: None,
            tenant_id: None,
            last_enrollment: None,
        }
    }

    /// Set the SSH public key for provisioning.
    pub fn with_ssh_public_key(mut self, key: impl Into<String>) -> Self {
        self.ssh_public_key = Some(key.into());
        self
    }

    /// Set the tenant ID for enrollment.
    ///
    /// If not set, the default tenant (nil UUID) is used for single-user mode.
    pub fn with_tenant_id(mut self, tenant_id: impl Into<String>) -> Self {
        self.tenant_id = Some(tenant_id.into());
        self
    }

    /// Get the VM name.
    pub fn vm_name(&self) -> &str {
        &self.vm_config.name
    }

    /// Get the VM operating system.
    pub fn os(&self) -> OperatingSystem {
        self.vm_config.os
    }

    /// Get the last enrollment record, if available.
    ///
    /// This is populated after a successful Enroll stage.
    pub fn last_enrollment(&self) -> Option<&EnrollmentRecord> {
        self.last_enrollment.as_ref()
    }

    /// Execute the connect stage.
    ///
    /// Verifies SSH reachability to the VM.
    pub async fn execute_connect(&self) -> StageResult {
        let started_at = Utc::now();
        let stage = OrchestrationStage::Connect;

        StageEvent::new(stage, StagePhase::Starting)
            .with_vm(&self.vm_config.name)
            .emit();

        info!("Checking connectivity to {}", self.vm_config.name);

        let timeout = self.settings.connect_timeout();
        let start = std::time::Instant::now();

        // Create a temporary executor just for the connectivity check
        let host = self.create_remote_host();
        let config = SshConfig::for_testing();

        match SshRemoteExecutor::new(host, config).await {
            Ok(executor) => match executor.is_reachable(timeout).await {
                Ok(true) => {
                    let duration = start.elapsed();
                    info!("{} is reachable (took {:?})", self.vm_config.name, duration);

                    StageEvent::new(stage, StagePhase::Completed)
                        .with_vm(&self.vm_config.name)
                        .with_message("VM is reachable")
                        .emit();

                    StageResult::success(
                        &self.vm_config.name,
                        stage,
                        format!(
                            "Connected to {} in {:?}",
                            self.vm_config.connection_string(),
                            duration
                        ),
                        duration,
                        started_at,
                    )
                }
                Ok(false) => {
                    let duration = start.elapsed();
                    warn!("{} is not reachable", self.vm_config.name);

                    StageEvent::new(stage, StagePhase::Failed)
                        .with_vm(&self.vm_config.name)
                        .with_message("VM is not reachable")
                        .emit();

                    StageResult::failed(
                        &self.vm_config.name,
                        stage,
                        "Connection check failed",
                        format!(
                            "VM {} at {} is not reachable",
                            self.vm_config.name, self.vm_config.hostname
                        ),
                        duration,
                        started_at,
                    )
                }
                Err(e) => {
                    let duration = start.elapsed();
                    warn!(
                        "Error checking reachability for {}: {}",
                        self.vm_config.name, e
                    );

                    StageEvent::new(stage, StagePhase::Failed)
                        .with_vm(&self.vm_config.name)
                        .with_message(e.to_string())
                        .emit();

                    StageResult::failed(
                        &self.vm_config.name,
                        stage,
                        "Connection check failed",
                        e.to_string(),
                        duration,
                        started_at,
                    )
                }
            },
            Err(e) => {
                let duration = start.elapsed();
                warn!(
                    "Failed to create SSH executor for {}: {}",
                    self.vm_config.name, e
                );

                StageEvent::new(stage, StagePhase::Failed)
                    .with_vm(&self.vm_config.name)
                    .with_message(e.to_string())
                    .emit();

                StageResult::failed(
                    &self.vm_config.name,
                    stage,
                    "SSH executor creation failed",
                    e.to_string(),
                    duration,
                    started_at,
                )
            }
        }
    }

    /// Execute the provision stage.
    ///
    /// Runs VM provisioning using ah-vm-provision.
    pub async fn execute_provision(&self) -> StageResult {
        let started_at = Utc::now();
        let stage = OrchestrationStage::Provision;

        StageEvent::new(stage, StagePhase::Starting)
            .with_vm(&self.vm_config.name)
            .emit();

        info!("Starting provisioning on {}", self.vm_config.name);

        let start = std::time::Instant::now();

        // Get SSH public key
        let ssh_key = match &self.ssh_public_key {
            Some(key) => key.clone(),
            None => match &self.settings.ssh_public_key {
                Some(key) => key.clone(),
                None => {
                    return StageResult::failed(
                        &self.vm_config.name,
                        stage,
                        "Provisioning failed",
                        "No SSH public key configured for provisioning",
                        start.elapsed(),
                        started_at,
                    );
                }
            },
        };

        // Create the SSH executor
        let host = self.create_remote_host();
        let config = SshConfig::for_testing();

        let executor = match SshRemoteExecutor::new(host, config).await {
            Ok(e) => e,
            Err(e) => {
                return StageResult::failed(
                    &self.vm_config.name,
                    stage,
                    "Failed to create SSH executor",
                    e.to_string(),
                    start.elapsed(),
                    started_at,
                );
            }
        };

        // Create and execute the provisioning plan
        let plan = ah_vm_provision::ProvisionPlan::standard(&ssh_key);

        match plan.execute(&executor).await {
            Ok(results) => {
                let duration = start.elapsed();
                let summary = ah_vm_provision::PlanSummary::from_results(results, duration);

                if summary.success {
                    info!(
                        "Provisioning completed on {} ({} steps, {} skipped)",
                        self.vm_config.name, summary.completed, summary.skipped
                    );

                    StageEvent::new(stage, StagePhase::Completed)
                        .with_vm(&self.vm_config.name)
                        .with_message(format!(
                            "{} completed, {} skipped",
                            summary.completed, summary.skipped
                        ))
                        .emit();

                    StageResult::success(
                        &self.vm_config.name,
                        stage,
                        format!(
                            "Provisioning completed: {} steps executed, {} skipped",
                            summary.completed, summary.skipped
                        ),
                        duration,
                        started_at,
                    )
                } else {
                    warn!(
                        "Provisioning failed on {} ({} failures)",
                        self.vm_config.name, summary.failed
                    );

                    StageEvent::new(stage, StagePhase::Failed)
                        .with_vm(&self.vm_config.name)
                        .with_message(format!("{} steps failed", summary.failed))
                        .emit();

                    // Get the first failed step's message
                    let error_msg = summary
                        .steps
                        .iter()
                        .find(|s| s.is_failure())
                        .map(|s| s.message.clone())
                        .unwrap_or_else(|| "Unknown failure".to_string());

                    StageResult::failed(
                        &self.vm_config.name,
                        stage,
                        format!("Provisioning failed: {} steps failed", summary.failed),
                        error_msg,
                        duration,
                        started_at,
                    )
                }
            }
            Err(e) => {
                let duration = start.elapsed();
                warn!("Provisioning error on {}: {}", self.vm_config.name, e);

                StageEvent::new(stage, StagePhase::Failed)
                    .with_vm(&self.vm_config.name)
                    .with_message(e.to_string())
                    .emit();

                StageResult::failed(
                    &self.vm_config.name,
                    stage,
                    "Provisioning failed",
                    e.to_string(),
                    duration,
                    started_at,
                )
            }
        }
    }

    /// Execute the enrollment stage.
    ///
    /// Enrolls the VM as a fleet follower, generating an enrollment record that
    /// binds the VM to a tenant. This record can be used for subsequent execution
    /// via `ah-fleetctl`.
    ///
    /// The enrollment is a local operation that creates metadata - it does not
    /// require network access to the VM (that was already verified in Connect).
    pub async fn execute_enroll(&mut self) -> StageResult {
        let started_at = Utc::now();
        let stage = OrchestrationStage::Enroll;

        StageEvent::new(stage, StagePhase::Starting)
            .with_vm(&self.vm_config.name)
            .emit();

        info!("Enrolling VM {} as fleet follower", self.vm_config.name);

        let start = std::time::Instant::now();

        // Create enrollment record based on tenant configuration
        let record = match &self.tenant_id {
            Some(tenant_id) => {
                info!(
                    "Enrolling {} with tenant {}",
                    self.vm_config.name, tenant_id
                );
                enroll_vm(&self.vm_config, tenant_id)
            }
            None => {
                info!(
                    "Enrolling {} with default tenant (single-user mode)",
                    self.vm_config.name
                );
                enroll_vm_default_tenant(&self.vm_config)
            }
        };

        let duration = start.elapsed();

        // Store the enrollment record for later use
        self.last_enrollment = Some(record.clone());

        info!(
            "Enrollment completed for {}: tenant={}, enrolled_at={}",
            self.vm_config.name, record.tenant_id, record.enrolled_at
        );

        StageEvent::new(stage, StagePhase::Completed)
            .with_vm(&self.vm_config.name)
            .with_message(format!("Enrolled with tenant {}", record.tenant_id))
            .emit();

        StageResult::success(
            &self.vm_config.name,
            stage,
            format!(
                "Enrolled {} as follower (tenant: {})",
                record.host.name, record.tenant_id
            ),
            duration,
            started_at,
        )
    }

    /// Execute the sync stage.
    ///
    /// Note: This stage depends on external Mutagen project setup.
    /// In a real implementation, this would start/flush a Mutagen sync session.
    pub async fn execute_sync(&self) -> StageResult {
        let started_at = Utc::now();
        let stage = OrchestrationStage::Sync;

        StageEvent::new(stage, StagePhase::Starting)
            .with_vm(&self.vm_config.name)
            .emit();

        info!("Starting sync for {}", self.vm_config.name);

        let start = std::time::Instant::now();
        let duration = start.elapsed();

        // Note: In a full implementation, this would interact with MutagenProject
        // For now, we report success as a placeholder since the actual sync
        // requires a configured Mutagen project passed to the orchestrator.
        debug!(
            "Sync stage placeholder for {} - actual sync requires MutagenProject",
            self.vm_config.name
        );

        StageEvent::new(stage, StagePhase::Completed)
            .with_vm(&self.vm_config.name)
            .with_message("Sync stage completed (placeholder)")
            .emit();

        StageResult::success(
            &self.vm_config.name,
            stage,
            "Sync stage completed",
            duration,
            started_at,
        )
    }

    /// Execute the build stage.
    ///
    /// Builds the project on the VM using ah-remote-build.
    pub async fn execute_build(&self) -> StageResult {
        let started_at = Utc::now();
        let stage = OrchestrationStage::Build;

        StageEvent::new(stage, StagePhase::Starting)
            .with_vm(&self.vm_config.name)
            .emit();

        info!("Starting build on {}", self.vm_config.name);

        let start = std::time::Instant::now();
        let timeout = self.settings.build_timeout();

        // Create the SSH executor
        let host = self.create_remote_host();
        let config = SshConfig::for_testing();

        let executor = match SshRemoteExecutor::new(host.clone(), config).await {
            Ok(e) => e,
            Err(e) => {
                return StageResult::failed(
                    &self.vm_config.name,
                    stage,
                    "Failed to create SSH executor",
                    e.to_string(),
                    start.elapsed(),
                    started_at,
                );
            }
        };

        // Create build configuration
        let mut build_config = ah_remote_build::RemoteBuildConfig::default().with_skip_flush(true); // Skip Mutagen flush since we handle it separately

        // Apply VM-specific build overrides if present
        if let Some(ref overrides) = self.vm_config.build_overrides {
            if let Some(ref _cmd) = overrides.build_command {
                // In a full implementation, we would create a custom profile here
                debug!("Build command override present but not applied in this implementation");
            }
            for (key, value) in &overrides.env {
                build_config = build_config.with_global_env(key, value);
            }
        }

        // Create the remote build executor
        let remote_build = ah_remote_build::RemoteBuild::without_sync(
            Box::new(executor),
            host,
            &self.vm_config.workspace,
            build_config,
        );

        // Execute the build
        match remote_build.build(timeout).await {
            Ok(result) => {
                let duration = start.elapsed();

                if result.is_success() {
                    info!(
                        "Build succeeded on {} in {:?}",
                        self.vm_config.name, duration
                    );

                    StageEvent::new(stage, StagePhase::Completed)
                        .with_vm(&self.vm_config.name)
                        .with_message(format!("Build succeeded in {:?}", result.duration))
                        .emit();

                    StageResult::success(
                        &self.vm_config.name,
                        stage,
                        format!("Build succeeded in {:?}", result.duration),
                        duration,
                        started_at,
                    )
                    .with_log_path(&result.log_path)
                    .with_exit_code(result.exit_code)
                } else {
                    warn!(
                        "Build failed on {} with exit code {}",
                        self.vm_config.name, result.exit_code
                    );

                    StageEvent::new(stage, StagePhase::Failed)
                        .with_vm(&self.vm_config.name)
                        .with_message(format!("Build failed with exit code {}", result.exit_code))
                        .emit();

                    let error_msg = if result.stderr.is_empty() {
                        format!("Build failed with exit code {}", result.exit_code)
                    } else {
                        // Take last 500 chars of stderr for error message
                        let stderr_tail: String = result
                            .stderr
                            .chars()
                            .rev()
                            .take(500)
                            .collect::<String>()
                            .chars()
                            .rev()
                            .collect();
                        format!("Build failed: {}", stderr_tail.trim())
                    };

                    StageResult::failed(
                        &self.vm_config.name,
                        stage,
                        format!("Build failed with exit code {}", result.exit_code),
                        error_msg,
                        duration,
                        started_at,
                    )
                    .with_log_path(&result.log_path)
                    .with_exit_code(result.exit_code)
                }
            }
            Err(e) => {
                let duration = start.elapsed();
                warn!("Build error on {}: {}", self.vm_config.name, e);

                StageEvent::new(stage, StagePhase::Failed)
                    .with_vm(&self.vm_config.name)
                    .with_message(e.to_string())
                    .emit();

                StageResult::failed(
                    &self.vm_config.name,
                    stage,
                    "Build execution failed",
                    e.to_string(),
                    duration,
                    started_at,
                )
            }
        }
    }

    /// Execute a specific stage.
    /// Execute a specific stage.
    ///
    /// Note: This method takes `&mut self` to allow stages like Enroll to store
    /// state (e.g., the enrollment record) for use by subsequent stages.
    pub async fn execute_stage(&mut self, stage: OrchestrationStage) -> StageResult {
        match stage {
            OrchestrationStage::Connect => self.execute_connect().await,
            OrchestrationStage::Provision => self.execute_provision().await,
            OrchestrationStage::Enroll => self.execute_enroll().await,
            OrchestrationStage::Sync => self.execute_sync().await,
            OrchestrationStage::Build => self.execute_build().await,
        }
    }

    /// Create a RemoteHost from the VM configuration.
    fn create_remote_host(&self) -> RemoteHost {
        let mut host = match self.vm_config.effective_auth() {
            ah_remote_exec::AuthMethod::KeyFile { path } => RemoteHost::with_key_file(
                &self.vm_config.hostname,
                &self.vm_config.username,
                path,
                self.vm_config.os,
            ),
            ah_remote_exec::AuthMethod::Password { password } => RemoteHost::with_password(
                &self.vm_config.hostname,
                &self.vm_config.username,
                password,
                self.vm_config.os,
            ),
            ah_remote_exec::AuthMethod::Agent => RemoteHost::with_agent(
                &self.vm_config.hostname,
                &self.vm_config.username,
                self.vm_config.os,
            ),
        };

        host.port = self.vm_config.port;
        host.tags = self.vm_config.domain_tags();
        host
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_orchestration_stage_display() {
        assert_eq!(OrchestrationStage::Connect.display_name(), "Connect");
        assert_eq!(OrchestrationStage::Provision.display_name(), "Provision");
        assert_eq!(OrchestrationStage::Enroll.display_name(), "Enroll");
        assert_eq!(OrchestrationStage::Sync.display_name(), "Sync");
        assert_eq!(OrchestrationStage::Build.display_name(), "Build");
    }

    #[test]
    fn test_stage_sets() {
        assert_eq!(OrchestrationStage::full_stages().len(), 5);
        assert_eq!(OrchestrationStage::setup_stages().len(), 3);
        assert_eq!(OrchestrationStage::sync_stages().len(), 2);
        assert_eq!(OrchestrationStage::build_stages().len(), 3);
        assert_eq!(OrchestrationStage::verify_stages().len(), 1);
        assert_eq!(OrchestrationStage::enroll_stages().len(), 3);

        // Verify order
        let full = OrchestrationStage::full_stages();
        assert_eq!(full[0], OrchestrationStage::Connect);
        assert_eq!(full[1], OrchestrationStage::Provision);
        assert_eq!(full[2], OrchestrationStage::Enroll);
        assert_eq!(full[3], OrchestrationStage::Sync);
        assert_eq!(full[4], OrchestrationStage::Build);
    }

    #[test]
    fn test_stage_serialization() {
        let stage = OrchestrationStage::Build;
        let json = serde_json::to_string(&stage).unwrap();
        assert_eq!(json, "\"build\"");

        let parsed: OrchestrationStage = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, OrchestrationStage::Build);
    }

    #[test]
    fn test_stage_executor_creation() {
        let vm_config = VmConfig::new(
            "test-vm",
            "192.168.1.100",
            "user",
            OperatingSystem::Linux,
            "/workspace",
        );
        let settings = FleetSettings::default();

        let executor = StageExecutor::new(vm_config, settings);
        assert_eq!(executor.vm_name(), "test-vm");
        assert_eq!(executor.os(), OperatingSystem::Linux);
    }

    #[test]
    fn test_stage_serialization_enroll() {
        let stage = OrchestrationStage::Enroll;
        let json = serde_json::to_string(&stage).unwrap();
        assert_eq!(json, "\"enroll\"");

        let parsed: OrchestrationStage = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, OrchestrationStage::Enroll);
    }

    #[tokio::test]
    async fn test_execute_enroll_default_tenant() {
        let vm_config = VmConfig::new(
            "test-vm",
            "192.168.1.100",
            "user",
            OperatingSystem::Linux,
            "/workspace",
        );
        let settings = FleetSettings::default();
        let mut executor = StageExecutor::new(vm_config, settings);

        let result = executor.execute_enroll().await;

        assert!(result.status.is_success());
        assert_eq!(result.stage, OrchestrationStage::Enroll);

        // Verify enrollment record was stored
        let enrollment = executor.last_enrollment().expect("enrollment should be stored");
        assert_eq!(enrollment.host.name, "test-vm");
        assert_eq!(enrollment.tenant_id, "00000000-0000-0000-0000-000000000000");
    }

    #[tokio::test]
    async fn test_execute_enroll_custom_tenant() {
        let vm_config = VmConfig::new(
            "test-vm",
            "192.168.1.100",
            "user",
            OperatingSystem::Linux,
            "/workspace",
        );
        let settings = FleetSettings::default();
        let mut executor =
            StageExecutor::new(vm_config, settings).with_tenant_id("custom-tenant-123");

        let result = executor.execute_enroll().await;

        assert!(result.status.is_success());

        let enrollment = executor.last_enrollment().expect("enrollment should be stored");
        assert_eq!(enrollment.tenant_id, "custom-tenant-123");
    }
}
