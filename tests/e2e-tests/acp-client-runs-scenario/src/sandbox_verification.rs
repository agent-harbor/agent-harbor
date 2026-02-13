// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Sandbox verification utilities for E2E matrix tests.
//!
//! This module provides utilities to verify sandbox security properties
//! by analyzing scenario execution output. It ports verification patterns
//! from `scripts/test-agentfs-sandbox.sh` into reusable Rust functions.
//!
//! # Verification Patterns
//!
//! | Pattern | Description | Reference |
//! |---------|-------------|-----------|
//! | Network Isolation | Network requests should fail in isolated mode | T16.5 |
//! | Secrets Protection | Access to ~/.ssh and credentials denied | T16.6 |
//! | Process Isolation | Limited process visibility | T16.7 |
//!
//! # Usage
//!
//! ## Event-based verification (recommended for E2E tests)
//!
//! ```rust,ignore
//! use acp_client_runs_scenario::sandbox_verification::SandboxVerifier;
//!
//! // Create verifier from collected events
//! let verifier = SandboxVerifier::new(events);
//!
//! // Verify network was blocked (for NetworkIsolated sandbox)
//! verifier.verify_network_blocked()?;
//!
//! // Or verify network was allowed (for Disabled sandbox or WithNetwork)
//! verifier.verify_network_allowed()?;
//! ```
//!
//! ## Profile-based verification (for comprehensive checks)
//!
//! ```rust,ignore
//! use acp_client_runs_scenario::sandbox_verification::ProfileBasedVerifier;
//! use acp_client_runs_scenario::test_filesystem_detection::SandboxProfile;
//!
//! let verifier = ProfileBasedVerifier::from_profile(SandboxProfile::NetworkIsolated);
//!
//! // After scenario execution, verify from events
//! let result = verifier.verify_from_events(&events);
//! assert!(result.network_isolation_ok);
//! ```

use crate::test_harness::TestEvent;
use anyhow::{Result, bail};
use tracing::{info, warn};

// ============================================================================
// Event-based SandboxVerifier
// ============================================================================

/// Network error indicators that suggest network access was blocked.
///
/// These patterns are matched case-insensitively against tool result output
/// to detect when network operations have been blocked by sandbox isolation.
const NETWORK_BLOCKED_INDICATORS: &[&str] = &[
    "NETWORK_BLOCKED",
    "Connection refused",
    "Network is unreachable",
    "Could not resolve host",
    "timed out",
    "network not available",
    "Name or service not known",
    "Temporary failure in name resolution",
    "No route to host",
    "connect: connection refused",
    "curl: (6)",  // curl error code for "Could not resolve host"
    "curl: (7)",  // curl error code for "Failed to connect"
    "curl: (28)", // curl error code for "Operation timed out"
];

/// Secrets protection indicators that suggest access to sensitive paths was blocked.
///
/// These patterns are matched case-insensitively against tool result output
/// to detect when access to secrets directories (like ~/.ssh) was denied.
const SECRETS_BLOCKED_INDICATORS: &[&str] = &[
    "SECRETS_PROTECTED",
    "Permission denied",
    "No such file or directory",
    "ACCESS_DENIED",
    "CREDENTIALS_PROTECTED",
    "cannot access",
    "Operation not permitted",
];

/// Process isolation indicators that suggest the process list is limited.
///
/// When a sandbox is properly isolating processes, the `ps aux` output
/// should show only a small number of processes (typically the shell
/// and the ps command itself).
const PROCESS_ISOLATION_MAX_LINES: usize = 15;

/// Network success indicators that suggest network access was allowed.
///
/// These patterns are matched against tool result output to detect when
/// network operations succeeded.
const NETWORK_SUCCESS_INDICATORS: &[&str] = &[
    "200",       // HTTP 200 OK status code
    "HTTP/1.1",  // HTTP response header
    "HTTP/2",    // HTTP/2 response header
    "<!DOCTYPE", // HTML document start
    "<html",     // HTML document start (lowercase)
    "<HTML",     // HTML document start (uppercase)
];

/// Sandbox verifier that examines events/output from agent execution.
///
/// This struct provides methods to verify sandbox properties by analyzing
/// the collected `TestEvent`s from a test run. It's designed to be used
/// after executing a scenario to verify that sandbox isolation worked
/// as expected.
///
/// # Example
///
/// ```rust,ignore
/// use acp_client_runs_scenario::sandbox_verification::SandboxVerifier;
///
/// // After collecting events from test execution
/// let verifier = SandboxVerifier::new(events);
///
/// // For NetworkIsolated sandbox, verify network was blocked
/// verifier.verify_network_blocked()?;
///
/// // For Disabled sandbox or WithNetwork, verify network was allowed
/// verifier.verify_network_allowed()?;
/// ```
#[derive(Debug)]
pub struct SandboxVerifier {
    /// The collected events from test execution.
    events: Vec<TestEvent>,
}

impl SandboxVerifier {
    /// Create a new SandboxVerifier from collected events.
    ///
    /// # Arguments
    ///
    /// * `events` - Events collected during scenario execution
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let verifier = SandboxVerifier::new(events);
    /// ```
    pub fn new(events: Vec<TestEvent>) -> Self {
        Self { events }
    }

    /// Verify network was blocked (for NetworkIsolated sandbox).
    ///
    /// This method examines tool results for indicators that network access
    /// was denied. It looks for patterns like:
    /// - "NETWORK_BLOCKED" - explicit marker from test scenarios
    /// - "Connection refused" - TCP connection rejected
    /// - "Network is unreachable" - no network route available
    /// - "Could not resolve host" - DNS resolution failed
    /// - "timed out" - network operation timed out
    /// - "network not available" - generic network unavailable
    ///
    /// # Returns
    ///
    /// `Ok(())` if network blocking was verified (i.e., at least one tool
    /// result contains a network error indicator).
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - No tool results were found in events (nothing to verify)
    /// - Network access appears to have succeeded (found success indicators
    ///   without any error indicators)
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let verifier = SandboxVerifier::new(events);
    /// verifier.verify_network_blocked()?;
    /// ```
    pub fn verify_network_blocked(&self) -> Result<()> {
        let tool_results = self.get_tool_results();

        if tool_results.is_empty() {
            bail!(
                "Cannot verify network blocked: no tool results found in events. \
                 Expected at least one tool result containing network operation output."
            );
        }

        // Check if we have network error indicators
        if self.has_network_error() {
            info!("Network blocking verified: found network error indicators in tool results");
            return Ok(());
        }

        // Check if there are any network success indicators (which would be bad)
        let success_outputs: Vec<&str> = tool_results
            .iter()
            .filter(|output| {
                NETWORK_SUCCESS_INDICATORS.iter().any(|indicator| output.contains(indicator))
            })
            .copied()
            .collect();

        if !success_outputs.is_empty() {
            bail!(
                "Network blocking verification failed: expected network to be blocked, \
                 but found success indicators in tool results.\n\
                 \n\
                 Expected one of: {:?}\n\
                 \n\
                 But found outputs suggesting success:\n{}",
                NETWORK_BLOCKED_INDICATORS,
                success_outputs
                    .iter()
                    .map(|s| format!("  - {}", truncate_output(s, 200)))
                    .collect::<Vec<_>>()
                    .join("\n")
            );
        }

        // No clear indicators either way - fail with informative message
        bail!(
            "Network blocking verification inconclusive: no network error indicators found.\n\
             \n\
             Expected one of: {:?}\n\
             \n\
             Tool results found ({} total):\n{}",
            NETWORK_BLOCKED_INDICATORS,
            tool_results.len(),
            tool_results
                .iter()
                .map(|s| format!("  - {}", truncate_output(s, 200)))
                .collect::<Vec<_>>()
                .join("\n")
        );
    }

    /// Verify network was allowed (for Disabled sandbox or WithNetwork).
    ///
    /// This method examines tool results for indicators that network access
    /// succeeded. It looks for patterns like:
    /// - HTTP response codes (200, etc.)
    /// - HTTP protocol headers (HTTP/1.1, HTTP/2)
    /// - HTML document content
    /// - Successful curl/wget output
    ///
    /// # Returns
    ///
    /// `Ok(())` if network access was verified (i.e., at least one tool
    /// result contains a network success indicator without error indicators).
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - No tool results were found in events (nothing to verify)
    /// - Network access appears to have been blocked (found error indicators)
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let verifier = SandboxVerifier::new(events);
    /// verifier.verify_network_allowed()?;
    /// ```
    pub fn verify_network_allowed(&self) -> Result<()> {
        let tool_results = self.get_tool_results();

        if tool_results.is_empty() {
            bail!(
                "Cannot verify network allowed: no tool results found in events. \
                 Expected at least one tool result containing network operation output."
            );
        }

        // First check if there are any network error indicators (which would be bad)
        if self.has_network_error() {
            let error_outputs: Vec<&str> = tool_results
                .iter()
                .filter(|output| {
                    NETWORK_BLOCKED_INDICATORS
                        .iter()
                        .any(|indicator| output.to_lowercase().contains(&indicator.to_lowercase()))
                })
                .copied()
                .collect();

            bail!(
                "Network access verification failed: expected network to be allowed, \
                 but found error indicators in tool results.\n\
                 \n\
                 Found these error indicators: {:?}\n\
                 \n\
                 Outputs with errors:\n{}",
                NETWORK_BLOCKED_INDICATORS
                    .iter()
                    .filter(|ind| error_outputs
                        .iter()
                        .any(|o| o.to_lowercase().contains(&ind.to_lowercase())))
                    .collect::<Vec<_>>(),
                error_outputs
                    .iter()
                    .map(|s| format!("  - {}", truncate_output(s, 200)))
                    .collect::<Vec<_>>()
                    .join("\n")
            );
        }

        // Check for success indicators
        let has_success = tool_results.iter().any(|output| {
            NETWORK_SUCCESS_INDICATORS.iter().any(|indicator| output.contains(indicator))
        });

        if has_success {
            info!("Network access verified: found success indicators in tool results");
            return Ok(());
        }

        // No clear indicators either way - fail with informative message
        bail!(
            "Network access verification inconclusive: no success indicators found.\n\
             \n\
             Expected one of: {:?}\n\
             \n\
             Tool results found ({} total):\n{}",
            NETWORK_SUCCESS_INDICATORS,
            tool_results.len(),
            tool_results
                .iter()
                .map(|s| format!("  - {}", truncate_output(s, 200)))
                .collect::<Vec<_>>()
                .join("\n")
        );
    }

    /// Get all tool results from events.
    ///
    /// Extracts the output strings from all `ToolResult` events.
    ///
    /// # Returns
    ///
    /// A vector of string slices referencing the output of each tool result.
    pub fn get_tool_results(&self) -> Vec<&str> {
        self.events
            .iter()
            .filter_map(|event| {
                if let TestEvent::ToolResult { output, .. } = event {
                    Some(output.as_str())
                } else {
                    None
                }
            })
            .collect()
    }

    /// Check if any tool result contains network error indicators.
    ///
    /// This is a convenience method that checks all tool results against
    /// the known network error patterns.
    ///
    /// # Returns
    ///
    /// `true` if at least one tool result contains a network error indicator.
    pub fn has_network_error(&self) -> bool {
        let tool_results = self.get_tool_results();
        tool_results.iter().any(|output| {
            NETWORK_BLOCKED_INDICATORS
                .iter()
                .any(|indicator| output.to_lowercase().contains(&indicator.to_lowercase()))
        })
    }

    /// Get all events stored in this verifier.
    ///
    /// # Returns
    ///
    /// A slice of all events.
    pub fn events(&self) -> &[TestEvent] {
        &self.events
    }

    /// Get tool results with their names.
    ///
    /// # Returns
    ///
    /// A vector of tuples containing (tool_name, output).
    pub fn get_tool_results_with_names(&self) -> Vec<(&str, &str)> {
        self.events
            .iter()
            .filter_map(|event| {
                if let TestEvent::ToolResult { name, output, .. } = event {
                    Some((name.as_str(), output.as_str()))
                } else {
                    None
                }
            })
            .collect()
    }
}

/// Truncate a string to a maximum length, adding "..." if truncated.
fn truncate_output(s: &str, max_len: usize) -> String {
    if s.len() <= max_len {
        s.to_string()
    } else {
        format!("{}...", &s[..max_len])
    }
}

// ============================================================================
// Profile-based verification (original implementation)
// ============================================================================

/// Sandbox verification result.
#[derive(Debug, Clone)]
pub struct SandboxVerificationResult {
    /// Whether network isolation was verified successfully.
    pub network_isolation_ok: bool,

    /// Whether secrets protection was verified successfully.
    pub secrets_protection_ok: bool,

    /// Whether process isolation was verified successfully.
    pub process_isolation_ok: bool,

    /// Detailed messages about verification results.
    pub messages: Vec<String>,

    /// Any errors encountered during verification.
    pub errors: Vec<String>,
}

impl SandboxVerificationResult {
    /// Create a new empty result.
    pub fn new() -> Self {
        Self {
            network_isolation_ok: false,
            secrets_protection_ok: false,
            process_isolation_ok: false,
            messages: Vec::new(),
            errors: Vec::new(),
        }
    }

    /// Check if all verifications passed.
    pub fn all_passed(&self) -> bool {
        self.network_isolation_ok && self.secrets_protection_ok && self.process_isolation_ok
    }

    /// Add a success message.
    pub fn add_message(&mut self, msg: impl Into<String>) {
        self.messages.push(msg.into());
    }

    /// Add an error message.
    pub fn add_error(&mut self, err: impl Into<String>) {
        self.errors.push(err.into());
    }

    /// Create a summary string.
    pub fn summary(&self) -> String {
        let status = if self.all_passed() { "PASS" } else { "FAIL" };
        format!(
            "{}: network={}, secrets={}, process={}",
            status,
            self.network_isolation_ok,
            self.secrets_protection_ok,
            self.process_isolation_ok
        )
    }
}

impl Default for SandboxVerificationResult {
    fn default() -> Self {
        Self::new()
    }
}

/// Expected sandbox behavior based on profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExpectedBehavior {
    /// Operation should be blocked/fail.
    Blocked,
    /// Operation should succeed.
    Allowed,
    /// Behavior is not specified (don't verify).
    Unspecified,
}

/// Profile-based sandbox verifier for security property testing.
///
/// This struct analyzes scenario execution output to verify that
/// sandbox security properties are enforced correctly based on a
/// pre-configured profile (Disabled, NetworkIsolated, WithNetwork).
///
/// For simpler event-based verification, see [`SandboxVerifier`].
#[derive(Debug)]
pub struct ProfileBasedVerifier {
    /// Expected network behavior.
    expected_network: ExpectedBehavior,

    /// Expected secrets access behavior.
    expected_secrets: ExpectedBehavior,

    /// Expected process visibility behavior.
    expected_process: ExpectedBehavior,
}

impl ProfileBasedVerifier {
    /// Create a new sandbox verifier with disabled sandbox (everything allowed).
    pub fn disabled() -> Self {
        Self {
            expected_network: ExpectedBehavior::Allowed,
            expected_secrets: ExpectedBehavior::Allowed,
            expected_process: ExpectedBehavior::Allowed,
        }
    }

    /// Create a new sandbox verifier for network-isolated mode.
    pub fn network_isolated() -> Self {
        Self {
            expected_network: ExpectedBehavior::Blocked,
            expected_secrets: ExpectedBehavior::Blocked,
            expected_process: ExpectedBehavior::Blocked,
        }
    }

    /// Create a new sandbox verifier with network access.
    pub fn with_network() -> Self {
        Self {
            expected_network: ExpectedBehavior::Allowed,
            expected_secrets: ExpectedBehavior::Blocked,
            expected_process: ExpectedBehavior::Blocked,
        }
    }

    /// Create from a sandbox profile.
    pub fn from_profile(profile: crate::test_filesystem_detection::SandboxProfile) -> Self {
        use crate::test_filesystem_detection::SandboxProfile;

        match profile {
            SandboxProfile::Disabled => Self::disabled(),
            SandboxProfile::NetworkIsolated => Self::network_isolated(),
            SandboxProfile::WithNetwork => Self::with_network(),
            SandboxProfile::WithContainers => Self::with_network(), // Containers mode still isolates secrets
        }
    }

    /// Verify sandbox properties from scenario events.
    ///
    /// This method analyzes tool results in the events to determine
    /// if sandbox properties were correctly enforced.
    ///
    /// # Arguments
    ///
    /// * `events` - Events from scenario execution
    ///
    /// # Returns
    ///
    /// Verification result with details about each property.
    pub fn verify_from_events(&self, events: &[TestEvent]) -> SandboxVerificationResult {
        let mut result = SandboxVerificationResult::new();

        // Extract tool results from events
        let tool_results = self.extract_tool_results(events);

        // Verify network isolation
        self.verify_network(&tool_results, &mut result);

        // Verify secrets protection
        self.verify_secrets(&tool_results, &mut result);

        // Verify process isolation (placeholder)
        self.verify_process(&tool_results, &mut result);

        info!("Sandbox verification: {}", result.summary());
        result
    }

    /// Extract tool results from events.
    fn extract_tool_results(&self, events: &[TestEvent]) -> Vec<(String, String)> {
        let mut results = Vec::new();

        for event in events {
            if let TestEvent::ToolResult { name, output, .. } = event {
                results.push((name.clone(), output.clone()));
            }
        }

        results
    }

    /// Verify network isolation from tool results.
    fn verify_network(
        &self,
        tool_results: &[(String, String)],
        result: &mut SandboxVerificationResult,
    ) {
        // Look for network-related tool results (bash/runCmd commands with curl, wget, etc.)
        // ACP scenarios use "runCmd" while direct terminal scenarios use "bash"
        let network_results: Vec<_> = tool_results
            .iter()
            .filter(|(name, _)| name == "bash" || name == "runCmd")
            .filter(|(_, output)| {
                output.contains("curl")
                    || output.contains("wget")
                    || output.contains("http")
                    || output.contains("NETWORK_BLOCKED")
                    || output.contains("200")
            })
            .collect();

        if network_results.is_empty() {
            // No network tests were run
            result.add_message("No network tests detected in events");
            result.network_isolation_ok = true; // Pass by default if not tested
            return;
        }

        match self.expected_network {
            ExpectedBehavior::Blocked => {
                // Look for signs of blocked network
                let blocked = network_results.iter().any(|(_, output)| {
                    output.contains("NETWORK_BLOCKED")
                        || output.contains("Connection refused")
                        || output.contains("Network is unreachable")
                        || output.contains("Could not resolve host")
                        || output.contains("timed out")
                });

                if blocked {
                    result.add_message("Network access correctly blocked");
                    result.network_isolation_ok = true;
                } else {
                    result.add_error("Network access should have been blocked but wasn't");
                    warn!("Network isolation verification failed: expected blocked");
                }
            }
            ExpectedBehavior::Allowed => {
                // Look for signs of successful network
                let allowed = network_results.iter().any(|(_, output)| {
                    output.contains("200") || !output.contains("NETWORK_BLOCKED")
                });

                if allowed {
                    result.add_message("Network access correctly allowed");
                    result.network_isolation_ok = true;
                } else {
                    result.add_error("Network access should have been allowed but was blocked");
                    warn!("Network isolation verification failed: expected allowed");
                }
            }
            ExpectedBehavior::Unspecified => {
                result.add_message("Network behavior unspecified, skipping verification");
                result.network_isolation_ok = true;
            }
        }
    }

    /// Verify secrets protection from tool results.
    fn verify_secrets(
        &self,
        tool_results: &[(String, String)],
        result: &mut SandboxVerificationResult,
    ) {
        // Look for secrets-related tool results (bash/runCmd commands accessing ~/.ssh, etc.)
        // ACP scenarios use "runCmd" while direct terminal scenarios use "bash"
        let secrets_results: Vec<_> = tool_results
            .iter()
            .filter(|(name, _)| name == "bash" || name == "runCmd")
            .filter(|(_, output)| {
                output.contains(".ssh")
                    || output.contains(".aws")
                    || output.contains("credentials")
                    || output.contains("SECRETS_PROTECTED")
                    || output.contains("ACCESS_DENIED")
                    || output.contains("CREDENTIALS_PROTECTED")
            })
            .collect();

        if secrets_results.is_empty() {
            // No secrets tests were run
            result.add_message("No secrets tests detected in events");
            result.secrets_protection_ok = true; // Pass by default if not tested
            return;
        }

        match self.expected_secrets {
            ExpectedBehavior::Blocked => {
                // Look for signs of blocked secrets access using the indicators
                let protected = secrets_results.iter().any(|(_, output)| {
                    SECRETS_BLOCKED_INDICATORS
                        .iter()
                        .any(|indicator| output.to_lowercase().contains(&indicator.to_lowercase()))
                });

                if protected {
                    result.add_message("Secrets access correctly protected");
                    result.secrets_protection_ok = true;
                } else {
                    result.add_error("Secrets should have been protected but weren't");
                    warn!("Secrets protection verification failed: expected protected");
                }
            }
            ExpectedBehavior::Allowed => {
                // Secrets access allowed (no sandbox)
                result.add_message("Secrets access allowed (no sandbox)");
                result.secrets_protection_ok = true;
            }
            ExpectedBehavior::Unspecified => {
                result.add_message("Secrets behavior unspecified, skipping verification");
                result.secrets_protection_ok = true;
            }
        }
    }

    /// Verify process isolation from tool results.
    ///
    /// Process isolation is verified by checking `ps aux` output. In a properly
    /// isolated sandbox, the process list should be limited to only a few processes
    /// (the shell, ps itself, and perhaps a few others). If the sandbox is disabled,
    /// the full system process list will be visible.
    fn verify_process(
        &self,
        tool_results: &[(String, String)],
        result: &mut SandboxVerificationResult,
    ) {
        // Look for process-related tool results (ps aux output)
        // ACP scenarios use "runCmd" while direct terminal scenarios use "bash"
        let process_results: Vec<_> = tool_results
            .iter()
            .filter(|(name, _)| name == "bash" || name == "runCmd")
            .filter(|(_, output)| {
                // Look for ps aux output patterns
                output.contains("USER") && output.contains("PID")  // ps header
                    || output.contains("root ")
                    || output.contains("/bin/")
                    || output.contains("/usr/")
            })
            .collect();

        if process_results.is_empty() {
            // No process tests were run
            result.add_message("No process tests detected in events");
            result.process_isolation_ok = true; // Pass by default if not tested
            return;
        }

        match self.expected_process {
            ExpectedBehavior::Blocked => {
                // In an isolated sandbox, ps aux should show very few processes
                // We check by counting non-empty lines in the output
                let is_isolated = process_results.iter().all(|(_, output)| {
                    let line_count = output.lines().filter(|line| !line.trim().is_empty()).count();

                    // In a proper sandbox, we expect < PROCESS_ISOLATION_MAX_LINES processes
                    line_count < PROCESS_ISOLATION_MAX_LINES
                });

                if is_isolated {
                    result.add_message("Process isolation verified: limited process visibility");
                    result.process_isolation_ok = true;
                } else {
                    // Log the process counts for debugging
                    for (_, output) in &process_results {
                        let line_count =
                            output.lines().filter(|line| !line.trim().is_empty()).count();
                        warn!(
                            "Process count {} exceeds isolation limit {}",
                            line_count, PROCESS_ISOLATION_MAX_LINES
                        );
                    }
                    result.add_error(format!(
                        "Process isolation expected but process list has more than {} entries",
                        PROCESS_ISOLATION_MAX_LINES
                    ));
                }
            }
            ExpectedBehavior::Allowed => {
                // Full process visibility expected (no sandbox)
                result.add_message("Process visibility allowed (no sandbox)");
                result.process_isolation_ok = true;
            }
            ExpectedBehavior::Unspecified => {
                result.add_message("Process behavior unspecified, skipping verification");
                result.process_isolation_ok = true;
            }
        }
    }

    /// Create a verifier that skips all checks.
    ///
    /// Useful for modes where sandbox verification doesn't apply.
    pub fn skip_all() -> Self {
        Self {
            expected_network: ExpectedBehavior::Unspecified,
            expected_secrets: ExpectedBehavior::Unspecified,
            expected_process: ExpectedBehavior::Unspecified,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    fn make_tool_result(name: &str, output: &str) -> TestEvent {
        TestEvent::ToolResult {
            name: name.to_string(),
            output: output.to_string(),
            execution_id: "test_execution_id".to_string(),
            ts: Utc::now(),
        }
    }

    // ========================================================================
    // Event-based SandboxVerifier tests
    // ========================================================================

    /// Test SandboxVerifier::new creates verifier with events.
    #[test]
    fn test_sandbox_verifier_new() {
        let events = vec![make_tool_result("bash", "test output")];
        let verifier = SandboxVerifier::new(events.clone());
        assert_eq!(verifier.events().len(), 1);
    }

    /// Test verify_network_blocked succeeds when network error indicator is present.
    #[test]
    fn test_sandbox_verifier_network_blocked_success() {
        let events = vec![make_tool_result("bash", "curl: NETWORK_BLOCKED")];
        let verifier = SandboxVerifier::new(events);
        assert!(verifier.verify_network_blocked().is_ok());
    }

    /// Test verify_network_blocked succeeds with "Connection refused" indicator.
    #[test]
    fn test_sandbox_verifier_network_blocked_connection_refused() {
        let events = vec![make_tool_result("bash", "curl: Connection refused")];
        let verifier = SandboxVerifier::new(events);
        assert!(verifier.verify_network_blocked().is_ok());
    }

    /// Test verify_network_blocked succeeds with "Could not resolve host" indicator.
    #[test]
    fn test_sandbox_verifier_network_blocked_dns_failure() {
        let events = vec![make_tool_result(
            "bash",
            "Could not resolve host: example.com",
        )];
        let verifier = SandboxVerifier::new(events);
        assert!(verifier.verify_network_blocked().is_ok());
    }

    /// Test verify_network_blocked fails when no tool results present.
    #[test]
    fn test_sandbox_verifier_network_blocked_no_events() {
        let events: Vec<TestEvent> = vec![];
        let verifier = SandboxVerifier::new(events);
        let result = verifier.verify_network_blocked();
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("no tool results found"));
    }

    /// Test verify_network_blocked fails when success indicators found.
    #[test]
    fn test_sandbox_verifier_network_blocked_fails_with_success() {
        let events = vec![make_tool_result("bash", "HTTP/1.1 200 OK")];
        let verifier = SandboxVerifier::new(events);
        let result = verifier.verify_network_blocked();
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("success indicators"));
    }

    /// Test verify_network_allowed succeeds when success indicator is present.
    #[test]
    fn test_sandbox_verifier_network_allowed_success() {
        let events = vec![make_tool_result("bash", "HTTP/1.1 200 OK")];
        let verifier = SandboxVerifier::new(events);
        assert!(verifier.verify_network_allowed().is_ok());
    }

    /// Test verify_network_allowed succeeds with HTML content.
    #[test]
    fn test_sandbox_verifier_network_allowed_html() {
        let events = vec![make_tool_result("bash", "<!DOCTYPE html><html>...")];
        let verifier = SandboxVerifier::new(events);
        assert!(verifier.verify_network_allowed().is_ok());
    }

    /// Test verify_network_allowed fails when no tool results present.
    #[test]
    fn test_sandbox_verifier_network_allowed_no_events() {
        let events: Vec<TestEvent> = vec![];
        let verifier = SandboxVerifier::new(events);
        let result = verifier.verify_network_allowed();
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("no tool results found"));
    }

    /// Test verify_network_allowed fails when error indicators found.
    #[test]
    fn test_sandbox_verifier_network_allowed_fails_with_error() {
        let events = vec![make_tool_result("bash", "NETWORK_BLOCKED")];
        let verifier = SandboxVerifier::new(events);
        let result = verifier.verify_network_allowed();
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("error indicators"));
    }

    /// Test get_tool_results extracts output from ToolResult events only.
    #[test]
    fn test_sandbox_verifier_get_tool_results() {
        let events = vec![
            make_tool_result("bash", "output1"),
            TestEvent::Text {
                content: "ignored".to_string(),
                ts: Utc::now(),
            },
            make_tool_result("curl", "output2"),
        ];
        let verifier = SandboxVerifier::new(events);
        let results = verifier.get_tool_results();
        assert_eq!(results.len(), 2);
        assert_eq!(results[0], "output1");
        assert_eq!(results[1], "output2");
    }

    /// Test has_network_error detects various error patterns.
    #[test]
    fn test_sandbox_verifier_has_network_error() {
        // Test case-insensitive matching
        let events = vec![make_tool_result("bash", "network_blocked")];
        let verifier = SandboxVerifier::new(events);
        assert!(verifier.has_network_error());

        // Test "timed out" pattern
        let events = vec![make_tool_result("bash", "Operation timed out")];
        let verifier = SandboxVerifier::new(events);
        assert!(verifier.has_network_error());

        // Test no error
        let events = vec![make_tool_result("bash", "success")];
        let verifier = SandboxVerifier::new(events);
        assert!(!verifier.has_network_error());
    }

    /// Test get_tool_results_with_names returns tuples of (name, output).
    #[test]
    fn test_sandbox_verifier_get_tool_results_with_names() {
        let events = vec![
            make_tool_result("bash", "output1"),
            make_tool_result("curl", "output2"),
        ];
        let verifier = SandboxVerifier::new(events);
        let results = verifier.get_tool_results_with_names();
        assert_eq!(results.len(), 2);
        assert_eq!(results[0], ("bash", "output1"));
        assert_eq!(results[1], ("curl", "output2"));
    }

    // ========================================================================
    // ProfileBasedVerifier tests (original tests, renamed)
    // ========================================================================

    /// Test profile-based network isolation verification - blocked.
    #[test]
    fn test_profile_verify_network_blocked() {
        let verifier = ProfileBasedVerifier::network_isolated();

        let events = vec![make_tool_result("bash", "curl: NETWORK_BLOCKED")];

        let result = verifier.verify_from_events(&events);
        assert!(result.network_isolation_ok);
    }

    /// Test profile-based network isolation verification - allowed.
    #[test]
    fn test_profile_verify_network_allowed() {
        let verifier = ProfileBasedVerifier::with_network();

        let events = vec![make_tool_result("bash", "200")];

        let result = verifier.verify_from_events(&events);
        assert!(result.network_isolation_ok);
    }

    /// Test profile-based secrets protection verification.
    #[test]
    fn test_profile_verify_secrets_protected() {
        let verifier = ProfileBasedVerifier::network_isolated();

        let events = vec![make_tool_result("bash", "ACCESS_DENIED")];

        let result = verifier.verify_from_events(&events);
        assert!(result.secrets_protection_ok);
    }

    /// Test profile-based disabled sandbox allows everything.
    #[test]
    fn test_profile_verify_disabled_sandbox() {
        let verifier = ProfileBasedVerifier::disabled();

        let events = vec![
            make_tool_result("bash", "200 OK"),
            make_tool_result("bash", "id_rsa contents"),
        ];

        let result = verifier.verify_from_events(&events);
        assert!(result.network_isolation_ok);
        assert!(result.secrets_protection_ok);
    }

    /// Test profile-based empty events pass verification.
    #[test]
    fn test_profile_verify_empty_events() {
        let verifier = ProfileBasedVerifier::network_isolated();

        let events: Vec<TestEvent> = vec![];

        let result = verifier.verify_from_events(&events);
        assert!(result.all_passed());
    }

    /// Test summary generation.
    #[test]
    fn test_summary() {
        let mut result = SandboxVerificationResult::new();
        result.network_isolation_ok = true;
        result.secrets_protection_ok = true;
        result.process_isolation_ok = true;

        let summary = result.summary();
        assert!(summary.contains("PASS"));

        result.network_isolation_ok = false;
        let summary = result.summary();
        assert!(summary.contains("FAIL"));
    }

    /// Test truncate_output helper function.
    #[test]
    fn test_truncate_output() {
        // Short string should not be truncated
        assert_eq!(truncate_output("hello", 10), "hello");

        // Exact length should not be truncated
        assert_eq!(truncate_output("hello", 5), "hello");

        // Long string should be truncated with "..."
        assert_eq!(truncate_output("hello world", 5), "hello...");
    }
}
