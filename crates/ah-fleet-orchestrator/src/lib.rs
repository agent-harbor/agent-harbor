// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fleet orchestration for multi-OS VM testing in Agent Harbor.
//!
//! This crate composes [`ah_remote_exec`], [`ah_vm_provision`], [`ah_mutagen_sync`],
//! and [`ah_remote_build`] into an end-to-end workflow for managing fleets of VMs.
//!
//! # Overview
//!
//! The fleet orchestrator provides:
//!
//! - **Parallel execution**: Run operations across multiple VMs simultaneously
//! - **Configurable concurrency**: Limit the number of concurrent VM operations
//! - **Stage-based workflow**: Connect, Provision, Sync, Build stages
//! - **Failure isolation**: A failure on one VM doesn't block others
//! - **Structured events**: JSON events for harness consumption
//!
//! # Architecture
//!
//! ```text
//! ┌─────────────────────────────────────────────────────────────────────┐
//! │                     Fleet Orchestrator                               │
//! │                                                                     │
//! │  FleetConfig ──► FleetOrchestrator ──► OrchestrationResult          │
//! │       │                 │                      │                    │
//! │       ▼                 ▼                      ▼                    │
//! │   VmConfig[]      StageExecutor[]        VmResult[]                 │
//! │                         │                                           │
//! │                         ▼                                           │
//! │           ┌─────────────┼─────────────┐                             │
//! │           │             │             │                             │
//! │           ▼             ▼             ▼                             │
//! │     ah-remote-exec  ah-vm-provision  ah-remote-build                │
//! │                         │                                           │
//! │                         ▼                                           │
//! │                  ah-mutagen-sync                                    │
//! └─────────────────────────────────────────────────────────────────────┘
//! ```
//!
//! # Quick Start
//!
//! ## Basic Orchestration
//!
//! ```ignore
//! use ah_fleet_orchestrator::{FleetConfig, FleetOrchestrator};
//! use std::path::Path;
//!
//! # tokio_test::block_on(async {
//! // Load configuration
//! let config = FleetConfig::from_file(Path::new("fleet.toml"))?;
//!
//! // Create orchestrator
//! let orchestrator = FleetOrchestrator::new(config);
//!
//! // Run full orchestration (connect + provision + sync + build)
//! let result = orchestrator.execute_full().await?;
//!
//! if result.success {
//!     println!("All {} VMs succeeded", result.success_count);
//! } else {
//!     println!("Failed VMs: {:?}", result.failed_vms());
//! }
//! # Ok::<(), ah_fleet_orchestrator::OrchestratorError>(())
//! # });
//! ```
//!
//! ## Custom Stage Execution
//!
//! ```ignore
//! use ah_fleet_orchestrator::{FleetOrchestrator, OrchestrationStage};
//!
//! # tokio_test::block_on(async {
//! let orchestrator = FleetOrchestrator::new(config);
//!
//! // Run only verify (connect) stage
//! let result = orchestrator.execute_verify().await?;
//!
//! // Or build without provisioning
//! let result = orchestrator.execute_build().await?;
//! # Ok::<(), ah_fleet_orchestrator::OrchestratorError>(())
//! # });
//! ```
//!
//! # Configuration
//!
//! ## Example fleet.toml
//!
//! ```toml
//! [fleet]
//! name = "dev-fleet"
//! concurrency = 3
//! connect-timeout-secs = 30
//!
//! [[vms]]
//! name = "linux-vm"
//! hostname = "192.168.8.75"
//! username = "zahary"
//! os = "linux"
//! tags = ["primary"]
//! workspace = "~/workspace"
//!
//! [[vms]]
//! name = "macos-vm"
//! hostname = "10.211.55.5"
//! username = "zahary"
//! os = "macos"
//! tags = ["secondary"]
//! workspace = "~/workspace"
//!
//! [[vms]]
//! name = "windows-vm"
//! hostname = "10.211.55.4"
//! username = "zahary"
//! os = "windows"
//! tags = ["secondary"]
//! workspace = "C:\\workspace"
//! ```
//!
//! # Orchestration Stages
//!
//! | Stage     | Description                                          |
//! |-----------|------------------------------------------------------|
//! | Connect   | SSH reachability check with timeout                  |
//! | Provision | Install Nix, tools, setup workspace (via M5B/M5C)    |
//! | Sync      | Start/flush Mutagen sync (via M5D)                   |
//! | Build     | Execute build on VM (via M5E build profiles)         |
//!
//! # CLI Subcommands
//!
//! The `ah-fleet-orchestrator` binary provides:
//!
//! - `setup`: Provision VMs (connect + provision)
//! - `sync`: Start/flush Mutagen sync (connect + sync)
//! - `build`: Build on all VMs (connect + sync + build)
//! - `full`: Run all stages
//! - `verify`: Verify all VMs are reachable
//!
//! # JSON Events
//!
//! The orchestrator emits structured JSON events via tracing for harness consumption:
//!
//! ```json
//! {"type":"stage_event","stage":"build","vm_name":"linux-vm","phase":"starting","timestamp_ms":1234567890}
//! ```
//!
//! # Error Handling
//!
//! The crate provides detailed error types via [`OrchestratorError`]:
//!
//! - `ConfigLoadFailed`: Failed to load configuration file
//! - `ConfigValidationFailed`: Configuration validation error
//! - `VmUnreachable`: VM is not reachable via SSH
//! - `ProvisionFailed`: Provisioning stage failed
//! - `SyncFailed`: Sync stage failed
//! - `BuildFailed`: Build stage failed
//!
//! # References
//!
//! - SSH remote execution: [`ah_remote_exec`]
//! - VM provisioning: [`ah_vm_provision`]
//! - Mutagen sync: [`ah_mutagen_sync`]
//! - Remote builds: [`ah_remote_build`]

#![forbid(unsafe_code)]
#![deny(missing_docs)]

pub mod config;
pub mod enrollment;
pub mod error;
pub mod execution;
pub mod leader_followers;
pub mod orchestrator;
pub mod result;
pub mod selector;
pub mod sharding;
pub mod stage;
pub mod table;
pub mod test_runner;
pub mod timeline;

// Re-export commonly used types at the crate root for convenience.
pub use config::{
    BuildOverrides, BuildSettings, DEFAULT_BUILD_TIMEOUT_SECS, DEFAULT_CONCURRENCY,
    DEFAULT_CONNECT_TIMEOUT_SECS, DEFAULT_PROVISION_TIMEOUT_SECS, DEFAULT_SYNC_TIMEOUT_SECS,
    FleetConfig, FleetSettings, SyncSettings, VmConfig, VmRole,
};
pub use error::{OrchestratorError, Result};
pub use orchestrator::{FleetOrchestrator, FleetOrchestratorBuilder};
pub use result::{OrchestrationResult, StageEvent, StagePhase, StageResult, VmResult, VmStatus};
pub use selector::TestSelector;
pub use sharding::{ShardAssignment, group_by_host, round_robin_schedule};
pub use stage::{OrchestrationStage, StageExecutor};
pub use table::{TableStyle, format_summary, format_table};
pub use test_runner::{FleetTestResult, HostTestResult};
pub use timeline::{TimelineEvent, TimelineWriter, read_timeline, write_summary};

// Re-export enrollment types.
pub use enrollment::{
    enroll_fleet, enroll_fleet_default_tenant, enroll_vm, enroll_vm_default_tenant,
    vm_to_fleet_host,
};

// Re-export execution types.
pub use execution::{
    ExecutionConfig, FleetExecResult, execute_mock, execute_with_selector, vms_to_fleet_hosts,
};

// Re-export leader/followers (M27) types.
pub use leader_followers::{
    DispatchPhase, FollowerProbe, FollowerSyncState, HostCommandRunner, HostRunOutcome,
    HostRunResult, LeaderFollowersError, MockFollowerProbe, MockHostRunner, MutagenFollowerProbe,
    RunEverywhereOutcome, SyncFenceOutcome, adapt_command_for_host, fs_snapshot_and_sync,
    roles_for_fleet, run_everywhere, select_targets, workspace_for,
};

// Re-export domain types that are part of our public API.
pub use ah_domain_types::{OperatingSystem, Tag};
pub use ah_followerd::EnrollmentRecord;
pub use ah_remote_exec::{AuthMethod, RemoteHost};
