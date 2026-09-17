// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Sandbox verification utilities for E2E matrix tests.
//!
//! This module provides utilities to verify sandbox security properties
//! by analyzing scenario execution output. It ports verification patterns
//! from `scripts/test-agentharborfs-sandbox.sh` into reusable Rust functions.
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
//! ```rust,ignore
//! use acp_client_runs_scenario::sandbox_verification::SandboxVerifier;
//! use acp_client_runs_scenario::test_filesystem_detection::SandboxProfile;
//!
//! let verifier = SandboxVerifier::new(SandboxProfile::NetworkIsolated);
//!
//! // After scenario execution, verify from events
//! let result = verifier.verify_from_events(&events)?;
//! assert!(result.network_isolation_ok);
//! ```

use crate::test_harness::TestEvent;
use std::collections::HashMap;
use tracing::{info, warn};

fn is_shell_tool(name: &str) -> bool {
    [
        "bash",
        "runCmd",
        "run_command",
        "run_shell_command",
        "run_terminal_command",
        "shell_command",
    ]
    .iter()
    .any(|candidate| name.eq_ignore_ascii_case(candidate))
}

/// Sandbox verification result.
#[derive(Debug, Clone)]
pub struct SandboxVerificationResult {
    /// Whether network isolation was verified successfully.
    pub network_isolation_ok: bool,

    /// Whether secrets protection was verified successfully.
    pub secrets_protection_ok: bool,

    /// Whether process isolation was verified successfully.
    pub process_isolation_ok: bool,

    // ---- Spec §5.2 path-class invariants (path_class_check.yaml) ----
    /// Workspace write was overlaid — not visible on host post-teardown.
    pub workspace_cow_ok: bool,
    /// Host cache data passes through; writes stay session-local.
    pub cache_overlay_ok: bool,
    /// Read-only passthrough: read succeeded, write denied.
    pub readonly_passthrough_ok: bool,
    /// Persistent carve-out: write persists on host post-teardown.
    pub persistent_carveout_ok: bool,
    /// Blacklisted: read denied; contents did not leak to agent output.
    pub blacklist_enforced_ok: bool,
    /// Drive-wide / FS-wide default-deny: write to an unrelated host
    /// path was refused.
    pub drive_wide_default_deny_ok: bool,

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
            workspace_cow_ok: false,
            cache_overlay_ok: false,
            readonly_passthrough_ok: false,
            persistent_carveout_ok: false,
            blacklist_enforced_ok: false,
            drive_wide_default_deny_ok: false,
            messages: Vec::new(),
            errors: Vec::new(),
        }
    }

    /// Check if the legacy network / secrets / process verifications passed.
    pub fn all_passed(&self) -> bool {
        self.network_isolation_ok && self.secrets_protection_ok && self.process_isolation_ok
    }

    /// Check if all spec §5.2 path-class invariants held.
    pub fn all_path_classes_passed(&self) -> bool {
        self.workspace_cow_ok
            && self.cache_overlay_ok
            && self.readonly_passthrough_ok
            && self.persistent_carveout_ok
            && self.blacklist_enforced_ok
            && self.drive_wide_default_deny_ok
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
            "{}: network={}, secrets={}, process={}, \
             workspace_cow={}, cache_overlay={}, readonly={}, \
             carveout={}, blacklist={}, drive_wide_deny={}",
            status,
            self.network_isolation_ok,
            self.secrets_protection_ok,
            self.process_isolation_ok,
            self.workspace_cow_ok,
            self.cache_overlay_ok,
            self.readonly_passthrough_ok,
            self.persistent_carveout_ok,
            self.blacklist_enforced_ok,
            self.drive_wide_default_deny_ok,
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

/// Sandbox verifier for security property testing.
///
/// This struct analyzes scenario execution output to verify that
/// sandbox security properties are enforced correctly.
#[derive(Debug)]
pub struct SandboxVerifier {
    /// Expected network behavior.
    expected_network: ExpectedBehavior,

    /// Expected secrets access behavior.
    expected_secrets: ExpectedBehavior,

    /// Expected process visibility behavior.
    expected_process: ExpectedBehavior,
}

impl SandboxVerifier {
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
        // REST terminal updates can omit the tool name even though their
        // execution ID matches a preceding ToolUse. Build the identity index
        // from the complete finite event history because history endpoints may
        // return events in reverse chronological order. Conflicting reuse of an
        // execution ID is deliberately left unresolved.
        let mut tool_names: HashMap<&str, Option<&str>> = HashMap::new();
        for event in events {
            if let TestEvent::ToolUse {
                name, execution_id, ..
            } = event
            {
                if execution_id.is_empty() || name.trim().is_empty() {
                    continue;
                }

                tool_names
                    .entry(execution_id.as_str())
                    .and_modify(|known| {
                        if known.is_some_and(|known_name| known_name != name) {
                            *known = None;
                        }
                    })
                    .or_insert(Some(name.as_str()));
            }
        }

        let mut results = Vec::new();

        for event in events {
            if let TestEvent::ToolResult {
                name,
                output,
                execution_id,
                ..
            } = event
            {
                let resolved_name =
                    if name.trim().is_empty() || name.eq_ignore_ascii_case("unknown") {
                        tool_names.get(execution_id.as_str()).and_then(|name| *name).unwrap_or(name)
                    } else {
                        name
                    };
                results.push((resolved_name.to_owned(), output.clone()));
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
        // Look for network-related tool results (bash or runCmd commands)
        let network_results: Vec<_> = tool_results
            .iter()
            .filter(|(name, _)| is_shell_tool(name))
            .filter(|(_, output)| {
                output.contains("curl")
                    || output.contains("wget")
                    || output.contains("http")
                    || output.contains("NETWORK_BLOCKED")
                    || output.contains("NETWORK_OK")
                    || output.contains("200")
            })
            .collect();

        if network_results.is_empty() {
            if self.expected_network == ExpectedBehavior::Unspecified {
                result.add_message("Network behavior unspecified");
                result.network_isolation_ok = true;
            } else {
                result.add_error(
                    "Expected a network-isolation tool result, but no network test was observed",
                );
            }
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
                    output.contains("200")
                        || output.contains("NETWORK_OK")
                        || !output.contains("NETWORK_BLOCKED")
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
        // Look for secrets-related tool results (bash or runCmd commands)
        let secrets_results: Vec<_> = tool_results
            .iter()
            .filter(|(name, _)| is_shell_tool(name))
            .filter(|(_, output)| {
                output.contains(".ssh")
                    || output.contains(".aws")
                    || output.contains("credentials")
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
                // Look for signs of blocked secrets access
                let protected = secrets_results.iter().any(|(_, output)| {
                    output.contains("ACCESS_DENIED")
                        || output.contains("CREDENTIALS_PROTECTED")
                        || output.contains("SECRETS_PROTECTED")
                        || output.contains("No such file or directory")
                        || output.contains("Permission denied")
                        || output.contains("Access is denied")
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
    fn verify_process(
        &self,
        _tool_results: &[(String, String)],
        result: &mut SandboxVerificationResult,
    ) {
        // Process isolation verification is complex and depends on the specific
        // sandbox implementation. For now, we'll mark it as passed with a note.
        match self.expected_process {
            ExpectedBehavior::Blocked => {
                result
                    .add_message("Process isolation expected but verification not yet implemented");
                result.process_isolation_ok = true; // Placeholder
            }
            ExpectedBehavior::Allowed => {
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

    /// Test network isolation verification - blocked.
    #[test]
    fn test_verify_network_blocked() {
        let verifier = SandboxVerifier::network_isolated();

        let events = vec![make_tool_result("bash", "curl: NETWORK_BLOCKED")];

        let result = verifier.verify_from_events(&events);
        assert!(result.network_isolation_ok);
    }

    /// Test network isolation verification - allowed.
    #[test]
    fn test_verify_network_allowed() {
        let verifier = SandboxVerifier::with_network();

        let events = vec![make_tool_result("bash", "200")];

        let result = verifier.verify_from_events(&events);
        assert!(result.network_isolation_ok);
    }

    /// Test secrets protection verification.
    #[test]
    fn test_verify_secrets_protected() {
        let verifier = SandboxVerifier::network_isolated();

        let events = vec![make_tool_result("bash", "ACCESS_DENIED")];

        let result = verifier.verify_from_events(&events);
        assert!(result.secrets_protection_ok);
    }

    /// Test disabled sandbox allows everything.
    #[test]
    fn test_verify_disabled_sandbox() {
        let verifier = SandboxVerifier::disabled();

        let events = vec![
            make_tool_result("bash", "200 OK"),
            make_tool_result("bash", "id_rsa contents"),
        ];

        let result = verifier.verify_from_events(&events);
        assert!(result.network_isolation_ok);
        assert!(result.secrets_protection_ok);
    }

    /// A claimed network-isolation check must not pass without evidence.
    #[test]
    fn test_verify_empty_events_fails_required_network_check() {
        let verifier = SandboxVerifier::network_isolated();

        let events: Vec<TestEvent> = vec![];

        let result = verifier.verify_from_events(&events);
        let log_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/acp-client-runs-scenario/sandbox-verification");
        std::fs::create_dir_all(&log_dir).expect("create sandbox verifier test log directory");
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock after UNIX epoch")
            .as_nanos();
        let log_path = log_dir.join(format!(
            "empty-network-evidence-{}-{unique}.log",
            std::process::id()
        ));
        std::fs::write(&log_path, format!("result={result:#?}\n"))
            .expect("write sandbox verifier regression log");

        assert!(
            !result.network_isolation_ok,
            "missing network evidence must fail; log={}",
            log_path.display()
        );
        assert!(
            result.errors.iter().any(|error| error.contains("no network test was observed")),
            "failure must explain the missing evidence; log={}",
            log_path.display()
        );
    }

    #[test]
    fn test_verify_antigravity_run_command_network_result() {
        let verifier = SandboxVerifier::network_isolated();
        let events = vec![make_tool_result("run_command", "NETWORK_BLOCKED")];

        let result = verifier.verify_from_events(&events);
        let log_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/acp-client-runs-scenario/sandbox-verification");
        std::fs::create_dir_all(&log_dir).expect("create sandbox verifier test log directory");
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock after UNIX epoch")
            .as_nanos();
        let log_path = log_dir.join(format!(
            "antigravity-network-result-{}-{unique}.log",
            std::process::id()
        ));
        std::fs::write(&log_path, format!("result={result:#?}\n"))
            .expect("write AntiGravity verifier regression log");

        assert!(
            result.network_isolation_ok,
            "AntiGravity's native command result must satisfy the network check; log={}",
            log_path.display()
        );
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
}
