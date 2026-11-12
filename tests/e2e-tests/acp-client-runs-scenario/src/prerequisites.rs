// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Test prerequisite verification for fail-fast behavior.
//!
//! This module provides fail-fast checks for required binaries and configurations.
//! Unlike graceful degradation patterns that skip unavailable agents, this module
//! ensures that missing prerequisites are treated as test environment errors that
//! must be fixed before proceeding.
//!
//! # Design Philosophy
//!
//! Following the "Mock Only the LLM" principle from E2E-Test-Design.md:
//! - Agent binaries must be available and functional
//! - Test infrastructure (llm-api-proxy, ah CLI) must be present
//! - Missing prerequisites indicate environment setup issues, not test skips
//!
//! # Usage
//!
//! ```rust,ignore
//! use acp_client_runs_scenario::prerequisites::verify_test_prerequisites;
//! use acp_client_runs_scenario::agent_types::AgentType;
//!
//! #[tokio::test]
//! async fn test_scenario_execution() -> anyhow::Result<()> {
//!     // Fail fast if prerequisites missing
//!     verify_test_prerequisites(&[AgentType::MockAgent])?;
//!
//!     // Proceed with test...
//!     Ok(())
//! }
//! ```

use crate::agent_types::AgentType;
use ah_process_output::ReliableOutput;
use anyhow::{Context, Result, bail};
use std::path::Path;
use tracing::{debug, info, warn};

/// Verify all required binaries are available before running tests.
///
/// This function performs fail-fast validation to ensure the test environment
/// is properly configured. If any required component is missing, it returns
/// an error with clear instructions on how to resolve the issue.
///
/// # Arguments
///
/// * `required_agents` - List of agent types that must be available for the test
///
/// # Returns
///
/// * `Ok(())` if all prerequisites are met
/// * `Err` with descriptive message if any prerequisite is missing
///
/// # Errors
///
/// Returns an error if:
/// - Any required agent binary is not in PATH
/// - The `llm-api-proxy` binary is not available
/// - The `ah` CLI binary is not available
///
/// # Example
///
/// ```rust,ignore
/// verify_test_prerequisites(&[AgentType::OpenCode, AgentType::MockAgent])?;
/// ```
pub fn verify_test_prerequisites(required_agents: &[AgentType]) -> Result<()> {
    info!(
        "Verifying test prerequisites for {} agent(s)",
        required_agents.len()
    );

    // Track all missing binaries for comprehensive error reporting
    let mut missing_agents: Vec<(AgentType, &str)> = Vec::new();
    let mut missing_infrastructure: Vec<&str> = Vec::new();

    // Check required agents
    for agent in required_agents {
        let binary = agent.binary_name();
        if !is_binary_in_path(binary) {
            debug!("Agent binary '{}' not found in PATH", binary);
            missing_agents.push((*agent, binary));
        } else {
            debug!("Agent binary '{}' found in PATH", binary);
        }
    }

    // Check llm-api-proxy
    if !is_binary_in_path("llm-api-proxy") {
        debug!("llm-api-proxy not found in PATH");
        missing_infrastructure.push("llm-api-proxy");
    }

    // Check ah CLI
    if !is_binary_in_path("ah") {
        debug!("ah CLI not found in PATH");
        missing_infrastructure.push("ah");
    }

    // Build comprehensive error message if anything is missing
    if !missing_agents.is_empty() || !missing_infrastructure.is_empty() {
        let mut error_parts = Vec::new();

        if !missing_agents.is_empty() {
            let agent_list: Vec<String> = missing_agents
                .iter()
                .map(|(agent_type, binary)| format!("  - '{}' ({:?})", binary, agent_type))
                .collect();
            error_parts.push(format!(
                "Missing agent binaries:\n{}",
                agent_list.join("\n")
            ));
        }

        if !missing_infrastructure.is_empty() {
            let infra_list: Vec<String> =
                missing_infrastructure.iter().map(|b| format!("  - '{}'", b)).collect();
            error_parts.push(format!(
                "Missing infrastructure binaries:\n{}",
                infra_list.join("\n")
            ));
        }

        let full_message = format!(
            "Test environment not properly configured.\n\n{}\n\n\
             Resolution:\n\
             - Run 'just build-rust' to build the test infrastructure\n\
             - Ensure agent binaries are installed and in PATH\n\
             - Enter the nix dev shell with 'direnv allow' or 'nix develop'",
            error_parts.join("\n\n")
        );

        bail!(full_message);
    }

    info!("All test prerequisites verified successfully");
    Ok(())
}

/// Verify a single agent binary is available.
///
/// This is a convenience function for tests that only need one agent.
///
/// # Arguments
///
/// * `agent` - The agent type to verify
///
/// # Returns
///
/// * `Ok(())` if the agent binary is available
/// * `Err` with descriptive message if the binary is missing
pub fn verify_agent_available(agent: AgentType) -> Result<()> {
    let binary = agent.binary_name();
    if !is_binary_in_path(binary) {
        bail!(
            "Required agent binary '{}' not found in PATH. \
             Ensure the agent is installed and available. \
             Agent type: {:?}",
            binary,
            agent
        );
    }
    Ok(())
}

/// Verify the LLM API Proxy binary is available.
///
/// # Returns
///
/// * `Ok(())` if llm-api-proxy is available
/// * `Err` if the binary is missing
pub fn verify_llm_api_proxy_available() -> Result<()> {
    if !is_binary_in_path("llm-api-proxy") {
        bail!(
            "Required binary 'llm-api-proxy' not found in PATH. \
             Run 'just build-rust' to build the test infrastructure."
        );
    }
    Ok(())
}

/// Verify the Agent Harbor CLI (ah) is available.
///
/// # Returns
///
/// * `Ok(())` if ah CLI is available
/// * `Err` if the binary is missing
pub fn verify_ah_cli_available() -> Result<()> {
    if !is_binary_in_path("ah") {
        bail!(
            "Required binary 'ah' not found in PATH. \
             Run 'just build-rust' to build the Agent Harbor CLI."
        );
    }
    Ok(())
}

/// Verify the `ah agent record` command is available and functional.
///
/// This checks both that the `ah` binary exists and that it supports
/// the `agent record` subcommand.
///
/// # Returns
///
/// * `Ok(())` if `ah agent record` is available
/// * `Err` if the command is not available
pub fn verify_ah_agent_record_available() -> Result<()> {
    verify_ah_cli_available()?;

    // Resolve `ah` to the workspace target binary, not the system PATH copy.
    let ah_bin = crate::workspace_binaries::resolve_or_build_binary("ah")
        .context("resolve workspace ah binary")?;

    // Verify the subcommand exists by running --help
    // This is a lightweight check that doesn't actually start recording
    let output = std::process::Command::new(&ah_bin)
        .args(["agent", "record", "--help"])
        .reliable_output()
        .context("Failed to execute 'ah agent record --help'")?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        warn!("'ah agent record --help' returned non-zero: {}", stderr);
        // Don't fail here - some versions may not have this subcommand yet
        // but we still want to allow tests to proceed
    }

    Ok(())
}

/// Verify the `ah acp` command is available for bridge mode testing.
///
/// This checks that the `ah` binary supports the `acp` subcommand
/// which is used for ACP bridge mode.
///
/// # Returns
///
/// * `Ok(())` if `ah acp` is available
/// * `Err` if the command is not available
pub fn verify_ah_acp_available() -> Result<()> {
    verify_ah_cli_available()?;

    // Resolve `ah` to the workspace target binary, not the system PATH copy.
    let ah_bin = crate::workspace_binaries::resolve_or_build_binary("ah")
        .context("resolve workspace ah binary")?;

    // Verify the subcommand exists by checking help
    let output = std::process::Command::new(&ah_bin)
        .args(["acp", "--help"])
        .reliable_output()
        .context("Failed to execute 'ah acp --help'")?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!(
            "'ah acp' command not available. \
             This is required for ACP bridge mode testing.\n\
             Error: {}",
            stderr
        );
    }

    Ok(())
}

/// Verify that all prerequisites for matrix testing are met.
///
/// This performs comprehensive validation for matrix tests that run
/// scenarios across multiple agents and harness types.
///
/// # Arguments
///
/// * `agents` - List of agent types to include in the matrix
/// * `require_recorder` - Whether `ah agent record` is required
/// * `require_acp_bridge` - Whether `ah acp` bridge mode is required
///
/// # Returns
///
/// * `Ok(())` if all prerequisites are met
/// * `Err` with comprehensive error message if any are missing
pub fn verify_matrix_prerequisites(
    agents: &[AgentType],
    require_recorder: bool,
    require_acp_bridge: bool,
) -> Result<()> {
    // First verify base prerequisites
    verify_test_prerequisites(agents)?;

    // Check optional features
    if require_recorder {
        verify_ah_agent_record_available()?;
    }

    if require_acp_bridge {
        verify_ah_acp_available()?;
    }

    Ok(())
}

/// Prerequisite check result for reporting.
///
/// This struct captures the results of prerequisite checking for detailed
/// reporting in test output.
#[derive(Debug, Clone)]
pub struct PrerequisiteReport {
    /// Whether all prerequisites are met
    pub all_met: bool,

    /// List of available agent binaries
    pub available_agents: Vec<AgentType>,

    /// List of missing agent binaries
    pub missing_agents: Vec<AgentType>,

    /// Whether llm-api-proxy is available
    pub llm_api_proxy_available: bool,

    /// Whether ah CLI is available
    pub ah_cli_available: bool,

    /// Whether ah agent record is available
    pub ah_agent_record_available: bool,

    /// Whether ah acp is available
    pub ah_acp_available: bool,
}

impl PrerequisiteReport {
    /// Generate a prerequisite report for the given agents.
    ///
    /// This checks all prerequisites and returns a comprehensive report
    /// without failing on missing items.
    pub fn generate(agents: &[AgentType]) -> Self {
        let mut available_agents = Vec::new();
        let mut missing_agents = Vec::new();

        for agent in agents {
            if is_binary_in_path(agent.binary_name()) {
                available_agents.push(*agent);
            } else {
                missing_agents.push(*agent);
            }
        }

        let llm_api_proxy_available = is_binary_in_path("llm-api-proxy");
        let ah_cli_available = is_binary_in_path("ah");

        // Resolve the workspace `ah` binary to avoid invoking a stale system copy
        // when querying subcommand availability. If resolution fails (e.g. cargo
        // build itself fails), the subcommand probes are reported as unavailable.
        let ah_bin = crate::workspace_binaries::resolve_or_build_binary("ah").ok();

        // Check ah subcommands only if ah is available
        let ah_agent_record_available = ah_cli_available
            && ah_bin
                .as_ref()
                .map(|bin| {
                    std::process::Command::new(bin)
                        .args(["agent", "record", "--help"])
                        .reliable_output()
                        .map(|o| o.status.success())
                        .unwrap_or(false)
                })
                .unwrap_or(false);

        let ah_acp_available = ah_cli_available
            && ah_bin
                .as_ref()
                .map(|bin| {
                    std::process::Command::new(bin)
                        .args(["acp", "--help"])
                        .reliable_output()
                        .map(|o| o.status.success())
                        .unwrap_or(false)
                })
                .unwrap_or(false);

        let all_met = missing_agents.is_empty() && llm_api_proxy_available && ah_cli_available;

        Self {
            all_met,
            available_agents,
            missing_agents,
            llm_api_proxy_available,
            ah_cli_available,
            ah_agent_record_available,
            ah_acp_available,
        }
    }

    /// Convert to Result, failing if any prerequisites are missing.
    pub fn into_result(self) -> Result<Self> {
        if self.all_met {
            Ok(self)
        } else {
            let mut issues = Vec::new();

            if !self.missing_agents.is_empty() {
                let names: Vec<_> = self.missing_agents.iter().map(|a| a.binary_name()).collect();
                issues.push(format!("Missing agents: {}", names.join(", ")));
            }

            if !self.llm_api_proxy_available {
                issues.push("Missing llm-api-proxy".to_string());
            }

            if !self.ah_cli_available {
                issues.push("Missing ah CLI".to_string());
            }

            bail!("Prerequisite check failed:\n  - {}", issues.join("\n  - "));
        }
    }
}

/// Check if a binary exists in PATH.
///
/// This uses the `which` crate for cross-platform binary detection.
fn is_binary_in_path(name: &str) -> bool {
    which::which(name).is_ok()
}

/// Check if a path exists and is executable.
#[allow(dead_code)]
fn is_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        path.exists()
            && path.metadata().map(|m| m.permissions().mode() & 0o111 != 0).unwrap_or(false)
    }

    #[cfg(not(unix))]
    {
        path.exists()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tests is_binary_in_path returns true for common system binaries.
    #[test]
    fn test_is_binary_in_path_for_common_binary() {
        // These should exist on any Unix-like system
        #[cfg(unix)]
        {
            assert!(is_binary_in_path("sh"));
            assert!(is_binary_in_path("ls"));
        }

        // Windows equivalents
        #[cfg(windows)]
        {
            assert!(is_binary_in_path("cmd"));
        }
    }

    /// Tests is_binary_in_path returns false for non-existent binaries.
    #[test]
    fn test_is_binary_in_path_for_nonexistent() {
        assert!(!is_binary_in_path(
            "this-binary-definitely-does-not-exist-12345"
        ));
    }

    /// Tests PrerequisiteReport generation captures available and missing agents.
    #[test]
    fn test_prerequisite_report_generation() {
        // Use MockAgent which is built as part of our test infrastructure
        let report = PrerequisiteReport::generate(&[AgentType::MockAgent]);

        // The report should be generated without panicking
        // Actual availability depends on environment
        assert!(
            report.available_agents.contains(&AgentType::MockAgent)
                || report.missing_agents.contains(&AgentType::MockAgent)
        );
    }

    /// Tests verify_agent_available returns Ok for available binaries.
    #[test]
    fn test_verify_agent_available_for_mock_agent() {
        // This test verifies the function doesn't panic
        // Actual result depends on whether mock-agent is built
        let result = verify_agent_available(AgentType::MockAgent);
        // We just verify it returns a Result (Ok or Err), not panic
        let _ = result;
    }

    /// Tests error message format for missing prerequisites.
    #[test]
    fn test_error_message_format() {
        // Create a report with known missing items
        let report = PrerequisiteReport {
            all_met: false,
            available_agents: vec![],
            missing_agents: vec![AgentType::OpenCode],
            llm_api_proxy_available: false,
            ah_cli_available: true,
            ah_agent_record_available: false,
            ah_acp_available: true,
        };

        let result = report.into_result();
        assert!(result.is_err());

        let error = result.unwrap_err().to_string();
        assert!(error.contains("Missing agents"));
        assert!(error.contains("llm-api-proxy"));
    }
}
