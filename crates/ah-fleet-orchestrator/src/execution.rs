// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Remote execution integration for fleet orchestration.
//!
//! This module provides the bridge between the fleet orchestrator and `ah-fleetctl`
//! for executing commands on enrolled VMs. It wraps the fleetctl execution APIs
//! to work with the orchestrator's configuration and result types.
//!
//! # Overview
//!
//! After VMs are enrolled (via the Enroll stage), commands can be executed across
//! the fleet using the execution APIs provided by this module. The execution flow:
//!
//! 1. Convert orchestrator [`VmConfig`] to fleetctl's `ExecArgs`
//! 2. Call `ah_fleetctl::perform_exec()` for mock or real execution
//! 3. Convert results back to orchestrator result types
//!
//! # Execution Modes
//!
//! The execution mode is controlled by the `mock_exec` flag:
//!
//! - **Mock mode** (default): Returns deterministic mock outputs without running commands.
//!   Useful for testing and dry-run scenarios.
//!
//! - **Real mode**: Executes commands via SSH through HTTP CONNECT proxy (if configured)
//!   or directly on local hosts (for development/testing).
//!
//! # Example
//!
//! ```ignore
//! use ah_fleet_orchestrator::{FleetConfig, execution::FleetExecutor};
//!
//! let config = FleetConfig::from_file("fleet.toml")?;
//! let executor = FleetExecutor::new(&config.vms);
//!
//! // Execute a command on all hosts
//! let result = executor.run_on_all(&["echo", "hello"], false)?;
//!
//! for host_result in result.results {
//!     println!("{}: exit {}", host_result.host.name, host_result.exit_code);
//! }
//! ```
//!
//! # References
//!
//! - fleetctl execution: [`ah_fleetctl::perform_exec`]
//! - Run-everywhere protocol: [`ah_domain_types::RunEverywhereOutcome`]

use ah_domain_types::{
    FleetHost, HostExecutionResult, RunEverywhereOutcome, RunEverywhereRequest, Tag,
    TargetSelector, TransportMethod,
};

use crate::config::VmConfig;

/// Convert VM configurations to fleet hosts for fleetctl execution.
///
/// This is similar to the enrollment conversion but focuses on the fields
/// needed for command execution rather than enrollment metadata.
pub fn vms_to_fleet_hosts(vms: &[VmConfig]) -> Vec<FleetHost> {
    vms.iter().map(vm_to_fleet_host).collect()
}

/// Convert a single VM configuration to a fleet host.
fn vm_to_fleet_host(vm: &VmConfig) -> FleetHost {
    let tags: Vec<Tag> = vm
        .tags
        .iter()
        .map(|t| {
            if t.contains('=') {
                let mut parts = t.splitn(2, '=');
                let key = parts.next().unwrap_or("tag").to_string();
                let value = parts.next().unwrap_or(t).to_string();
                Tag { key, value }
            } else {
                Tag {
                    key: "tag".to_string(),
                    value: t.clone(),
                }
            }
        })
        .collect();

    FleetHost {
        name: vm.name.clone(),
        os: vm.os,
        tags,
        transports: TransportMethod::preference_order(),
        address: Some(vm.hostname.clone()),
        ssh_user: Some(vm.username.clone()),
        ssh_port: if vm.port != 22 { Some(vm.port) } else { None },
        ssh_identity: None,
    }
}

/// Execution configuration for fleet commands.
#[derive(Debug, Clone)]
pub struct ExecutionConfig {
    /// Fleet name for session metadata.
    pub fleet_name: String,

    /// Whether to use mock execution (default: true).
    pub mock_exec: bool,

    /// Whether to run in non-interactive mode.
    pub non_interactive: bool,
}

impl Default for ExecutionConfig {
    fn default() -> Self {
        Self {
            fleet_name: "orchestrator-fleet".to_string(),
            mock_exec: true,
            non_interactive: true,
        }
    }
}

impl ExecutionConfig {
    /// Create execution config for real (non-mock) execution.
    pub fn real() -> Self {
        Self {
            mock_exec: false,
            ..Default::default()
        }
    }

    /// Set the fleet name.
    pub fn with_fleet_name(mut self, name: impl Into<String>) -> Self {
        self.fleet_name = name.into();
        self
    }
}

/// Execute commands on fleet hosts using mock execution.
///
/// This function creates the run-everywhere envelope and executes commands
/// using `ah_followerd::execute_mock`. It's useful for testing and dry-runs.
///
/// # Arguments
///
/// * `hosts` - Fleet hosts to execute on
/// * `command` - Command and arguments to execute
/// * `config` - Execution configuration
///
/// # Returns
///
/// A tuple of (request, outcome) containing the execution envelope and results.
pub fn execute_mock(
    hosts: &[FleetHost],
    command: &[String],
    config: &ExecutionConfig,
) -> Result<(RunEverywhereRequest, RunEverywhereOutcome), String> {
    let runtime = ah_followerd::FollowerRuntime {
        mock_exec: config.mock_exec,
        non_interactive: config.non_interactive,
    };

    let selector = TargetSelector {
        hosts: vec![],
        tags: vec![],
        all: true,
    };

    let leader = hosts
        .first()
        .map(|h| h.name.clone())
        .unwrap_or_else(|| format!("{}-leader", config.fleet_name));

    let (session, results) = ah_followerd::execute_mock(
        "orchestrator-session",
        &config.fleet_name,
        &leader,
        &selector,
        hosts,
        command,
        &runtime,
    )
    .map_err(|e| e.to_string())?;

    let fence = ah_followerd::stub_fence(&session);

    let request = RunEverywhereRequest {
        selectors: selector,
        transport_preference: TransportMethod::preference_order(),
        filesets: vec![],
    };

    let outcome = RunEverywhereOutcome {
        session,
        fence: Some(fence),
        results,
    };

    Ok((request, outcome))
}

/// Execute commands on selected hosts.
///
/// This is a higher-level function that handles host selection via tags or names.
///
/// # Arguments
///
/// * `hosts` - All available fleet hosts
/// * `selector` - Target selector (by name, tag, or all)
/// * `command` - Command and arguments to execute
/// * `config` - Execution configuration
///
/// # Returns
///
/// The execution outcome with per-host results.
pub fn execute_with_selector(
    hosts: &[FleetHost],
    selector: &TargetSelector,
    command: &[String],
    config: &ExecutionConfig,
) -> Result<RunEverywhereOutcome, String> {
    let matched = selector.select(hosts);
    if matched.is_empty() {
        return Err("no hosts matched selector".to_string());
    }

    let runtime = ah_followerd::FollowerRuntime {
        mock_exec: config.mock_exec,
        non_interactive: config.non_interactive,
    };

    let leader = hosts
        .first()
        .map(|h| h.name.clone())
        .unwrap_or_else(|| format!("{}-leader", config.fleet_name));

    let (session, results) = ah_followerd::execute_mock(
        "orchestrator-session",
        &config.fleet_name,
        &leader,
        selector,
        hosts,
        command,
        &runtime,
    )
    .map_err(|e| e.to_string())?;

    let fence = ah_followerd::stub_fence(&session);

    Ok(RunEverywhereOutcome {
        session,
        fence: Some(fence),
        results,
    })
}

/// Simple execution result for orchestrator use.
#[derive(Debug, Clone)]
pub struct FleetExecResult {
    /// Per-host execution results.
    pub host_results: Vec<HostExecutionResult>,

    /// Overall success (all hosts exited 0).
    pub success: bool,

    /// Number of successful hosts.
    pub success_count: usize,

    /// Number of failed hosts.
    pub failure_count: usize,
}

impl FleetExecResult {
    /// Create a result from individual host results.
    pub fn from_results(results: Vec<HostExecutionResult>) -> Self {
        let success_count = results.iter().filter(|r| r.exit_code == 0).count();
        let failure_count = results.len() - success_count;

        Self {
            success: failure_count == 0,
            success_count,
            failure_count,
            host_results: results,
        }
    }

    /// Get names of hosts that failed.
    pub fn failed_hosts(&self) -> Vec<&str> {
        self.host_results
            .iter()
            .filter(|r| r.exit_code != 0)
            .map(|r| r.host.name.as_str())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_domain_types::OperatingSystem;

    fn test_vm(name: &str, os: OperatingSystem) -> VmConfig {
        VmConfig::new(name, "192.168.1.100", "testuser", os, "/workspace")
    }

    #[test]
    fn test_vm_to_fleet_host() {
        let vm = test_vm("linux-vm", OperatingSystem::Linux);
        let host = vm_to_fleet_host(&vm);

        assert_eq!(host.name, "linux-vm");
        assert_eq!(host.os, OperatingSystem::Linux);
        assert_eq!(host.ssh_address(), "192.168.1.100");
    }

    #[test]
    fn test_vms_to_fleet_hosts() {
        let vms = vec![
            test_vm("vm1", OperatingSystem::Linux),
            test_vm("vm2", OperatingSystem::Windows),
        ];

        let hosts = vms_to_fleet_hosts(&vms);

        assert_eq!(hosts.len(), 2);
        assert_eq!(hosts[0].name, "vm1");
        assert_eq!(hosts[1].name, "vm2");
    }

    #[test]
    fn test_execution_config_default() {
        let config = ExecutionConfig::default();
        assert!(config.mock_exec);
        assert!(config.non_interactive);
    }

    #[test]
    fn test_execution_config_real() {
        let config = ExecutionConfig::real();
        assert!(!config.mock_exec);
    }

    #[test]
    fn test_execute_mock_basic() {
        let hosts = vec![
            FleetHost {
                name: "host1".to_string(),
                os: OperatingSystem::Linux,
                tags: vec![],
                transports: TransportMethod::preference_order(),
                address: None,
                ssh_user: None,
                ssh_port: None,
                ssh_identity: None,
            },
            FleetHost {
                name: "host2".to_string(),
                os: OperatingSystem::Macos,
                tags: vec![],
                transports: TransportMethod::preference_order(),
                address: None,
                ssh_user: None,
                ssh_port: None,
                ssh_identity: None,
            },
        ];

        let command = vec!["echo".to_string(), "hello".to_string()];
        let config = ExecutionConfig::default();

        let (request, outcome) = execute_mock(&hosts, &command, &config).unwrap();

        assert!(request.selectors.all);
        assert_eq!(outcome.results.len(), 2);

        for result in &outcome.results {
            assert_eq!(result.exit_code, 0);
            assert!(result.stdout.is_some()); // Mock exec returns mock output
        }
    }

    #[test]
    fn test_execute_with_selector_all() {
        let hosts = vec![FleetHost {
            name: "host1".to_string(),
            os: OperatingSystem::Linux,
            tags: vec![],
            transports: TransportMethod::preference_order(),
            address: None,
            ssh_user: None,
            ssh_port: None,
            ssh_identity: None,
        }];

        let selector = TargetSelector {
            hosts: vec![],
            tags: vec![],
            all: true,
        };

        let command = vec!["echo".to_string(), "test".to_string()];
        let config = ExecutionConfig::default();

        let outcome = execute_with_selector(&hosts, &selector, &command, &config).unwrap();
        assert_eq!(outcome.results.len(), 1);
    }

    #[test]
    fn test_execute_with_selector_by_name() {
        let hosts = vec![
            FleetHost {
                name: "host1".to_string(),
                os: OperatingSystem::Linux,
                tags: vec![],
                transports: TransportMethod::preference_order(),
                address: None,
                ssh_user: None,
                ssh_port: None,
                ssh_identity: None,
            },
            FleetHost {
                name: "host2".to_string(),
                os: OperatingSystem::Macos,
                tags: vec![],
                transports: TransportMethod::preference_order(),
                address: None,
                ssh_user: None,
                ssh_port: None,
                ssh_identity: None,
            },
        ];

        let selector = TargetSelector {
            hosts: vec!["host1".to_string()],
            tags: vec![],
            all: false,
        };

        let command = vec!["echo".to_string(), "test".to_string()];
        let config = ExecutionConfig::default();

        let outcome = execute_with_selector(&hosts, &selector, &command, &config).unwrap();
        assert_eq!(outcome.results.len(), 1);
        assert_eq!(outcome.results[0].host.name, "host1");
    }

    #[test]
    fn test_execute_with_selector_no_match() {
        let hosts = vec![FleetHost {
            name: "host1".to_string(),
            os: OperatingSystem::Linux,
            tags: vec![],
            transports: TransportMethod::preference_order(),
            address: None,
            ssh_user: None,
            ssh_port: None,
            ssh_identity: None,
        }];

        let selector = TargetSelector {
            hosts: vec!["nonexistent".to_string()],
            tags: vec![],
            all: false,
        };

        let command = vec!["echo".to_string(), "test".to_string()];
        let config = ExecutionConfig::default();

        let result = execute_with_selector(&hosts, &selector, &command, &config);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("no hosts matched"));
    }

    #[test]
    fn test_fleet_exec_result() {
        let results = vec![
            HostExecutionResult {
                host: ah_domain_types::HostRef {
                    name: "host1".to_string(),
                    os: Some(OperatingSystem::Linux),
                },
                os: OperatingSystem::Linux,
                transport: TransportMethod::Direct,
                path: None,
                exit_code: 0,
                stdout: Some("success".to_string()),
                stderr: None,
                filesets: vec![],
            },
            HostExecutionResult {
                host: ah_domain_types::HostRef {
                    name: "host2".to_string(),
                    os: Some(OperatingSystem::Macos),
                },
                os: OperatingSystem::Macos,
                transport: TransportMethod::Direct,
                path: None,
                exit_code: 1,
                stdout: None,
                stderr: Some("error".to_string()),
                filesets: vec![],
            },
        ];

        let exec_result = FleetExecResult::from_results(results);

        assert!(!exec_result.success);
        assert_eq!(exec_result.success_count, 1);
        assert_eq!(exec_result.failure_count, 1);
        assert_eq!(exec_result.failed_hosts(), vec!["host2"]);
    }
}
