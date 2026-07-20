// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Idempotent VM provisioning over SSH for Agent Harbor fleets.
//!
//! This crate provides a library and CLI for provisioning virtual machines
//! with the necessary tools and configuration for Agent Harbor operations.
//! Provisioning is performed over SSH using the `ah-remote-exec` crate.
//!
//! # Features
//!
//! - **Idempotent execution**: Steps check preconditions before executing
//! - **Multi-OS support**: Linux, macOS, and Windows (partial)
//! - **Nix-based package management**: Uses Nix for consistent tool installation
//! - **Structured progress events**: JSON events for harness consumption
//! - **Verification mode**: Check state without making changes
//!
//! # Provisioning Steps
//!
//! The standard provisioning plan includes:
//!
//! 1. **OS Detection**: Identify the remote operating system
//! 2. **Nix Installation**: Install the Nix package manager (Linux/macOS)
//! 3. **Build Prerequisites**: Install git, curl, rsync via Nix
//! 4. **SSH Key Setup**: Configure authorized keys for fleet access
//! 5. **Workspace Setup**: Create the standard workspace directory
//!
//! # Quick Start
//!
//! ## Using the Standard Plan
//!
//! ```ignore
//! use ah_vm_provision::{ProvisionPlan, PlanSummary};
//! use ah_remote_exec::{SshRemoteExecutor, RemoteHost, SshConfig};
//! use ah_domain_types::OperatingSystem;
//!
//! # tokio_test::block_on(async {
//! // Configure the remote host
//! let host = RemoteHost::with_key_file(
//!     "server.example.com",
//!     "admin",
//!     "/path/to/ssh/key",
//!     OperatingSystem::Linux,
//! );
//!
//! // Create SSH executor
//! let executor = SshRemoteExecutor::new(host, SshConfig::default()).await?;
//!
//! // Create and execute the standard provisioning plan
//! let plan = ProvisionPlan::standard("ssh-ed25519 AAAA... fleet@example.com");
//! let results = plan.execute(&executor).await?;
//!
//! // Create summary
//! let summary = PlanSummary::from_results(results, std::time::Duration::from_secs(60));
//! println!("Provisioning {}", if summary.success { "succeeded" } else { "failed" });
//! # Ok::<(), ah_vm_provision::ProvisionError>(())
//! # });
//! ```
//!
//! ## Using the Mock Executor for Testing
//!
//! ```
//! use ah_vm_provision::{ProvisionPlan, steps::OsDetectionStep};
//! use ah_remote_exec::{MockRemoteExecutor, ScriptedResponse};
//! use std::sync::Arc;
//!
//! # tokio_test::block_on(async {
//! // Create mock executor with scripted responses
//! let mut mock = MockRemoteExecutor::new("test-host", "testuser");
//! mock.script_response("uname -s", ScriptedResponse::success("Linux\n"));
//! mock.script_response("uname -r", ScriptedResponse::success("5.15.0\n"));
//!
//! // Create a minimal plan for testing
//! let mut plan = ProvisionPlan::new();
//! plan.add_step(Arc::new(OsDetectionStep::new()));
//!
//! // Verify would run the plan
//! let results = plan.execute(&mock).await.unwrap();
//! assert_eq!(results.len(), 1);
//! # });
//! ```
//!
//! ## Verify Mode
//!
//! Check what would be executed without making changes:
//!
//! ```ignore
//! let plan = ProvisionPlan::standard("ssh-ed25519 AAAA...");
//! let results = plan.verify(&executor).await?;
//!
//! for result in results {
//!     println!("{}: {}", result.step_name, result.message);
//! }
//! ```
//!
//! # Configuration
//!
//! Provisioning can be configured via TOML files:
//!
//! ```toml
//! [target]
//! host = "192.168.1.100"
//! username = "admin"
//!
//! [target.auth]
//! key_file = { path = "/path/to/key" }
//!
//! [provisioning]
//! ssh_public_key = "ssh-ed25519 AAAA... fleet@example.com"
//!
//! [options]
//! verify_only = false
//! ```
//!
//! # Progress Events
//!
//! The crate emits structured JSON events via the `tracing` crate that can
//! be consumed by test harnesses and monitoring tools:
//!
//! ```json
//! {"type":"provision_step","step_name":"NixInstall","phase":"executing","timestamp_ms":1234567890}
//! ```
//!
//! # Error Handling
//!
//! The crate provides detailed error types via [`ProvisionError`]:
//!
//! - `StepFailed`: A provisioning step failed
//! - `StepUnsupported`: Step is not supported on the target OS
//! - `OsDetectionFailed`: Could not detect the remote OS
//! - `InvalidConfig`: Configuration validation failed
//! - `RemoteExec`: Propagated from `ah-remote-exec`
//!
//! # References
//!
//! - Nix installation: <https://nixos.org/download.html>
//! - OpenSSH authorized_keys: <https://man.openbsd.org/sshd.8>

#![forbid(unsafe_code)]
#![deny(missing_docs)]

pub mod config;
pub mod error;
pub mod guest_readiness;
pub mod plan;
pub mod sipoff;
pub mod step;
pub mod steps;

// Re-export commonly used types at the crate root.
pub use config::{
    AuthMethod, EnrollmentConfig, FollowerConfig, FollowerInstallModeConfig, ProvisionConfig,
    ProvisioningConfig, StepOptions, SyncIgnoreConfig, TargetConfig, ZfsFilesystemKind,
    ZfsSetupConfig,
};
pub use error::{ProvisionError, Result};
pub use guest_readiness::{
    AmfiState, DevMode, EsReadiness, Packaging, Prerequisite, SipProtection, SipState,
    es_client_ready, parse_boot_args, parse_developer_mode, parse_sip_status,
};
pub use plan::{PlanPhase, PlanProgressEvent, PlanSummary, ProvisionPlan};
pub use sipoff::{
    AmfiReport, CommandOutput, CommandRunner, OrchestratorConfig, ReadinessReport,
    SipOffOrchestrator, SipReport, StepRecord, SystemCommandRunner, aggregate_readiness,
    default_ephemeral_name, packaging_str,
};
pub use step::{ProvisionStep, StepPhase, StepProgressEvent, StepResult, StepStatus};

// Re-export domain types that are part of our public API.
pub use ah_domain_types::OperatingSystem;
pub use ah_remote_exec::{ExecOutput, MockRemoteExecutor, RemoteExecutor, ScriptedResponse};

// Re-export step types for use by callers who want to create custom plans.
pub use steps::{
    EnrollmentRecord, FleetEnrollStep, FollowerInstallMode, FollowerInstallStep, ZfsSetupStep,
};
