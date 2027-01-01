// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Quick installation self-test for Agent Harbor packages.
//!
//! This module provides fast verification that all installed components work correctly.
//! It's designed to run after package installation to catch issues like:
//!   - Missing Node.js interpreter for claude-code-acp
//!   - Missing runtime libraries (glibc version issues, libseccomp)
//!   - FUSE not available
//!   - Sandbox not functional
//!
//! The tests are non-destructive and should complete in under 2 seconds.

use ah_process_output::ReliableOutput;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::process::Command;
use std::time::{Duration, Instant};
use tracing::{debug, info};

/// Result of a single self-test check
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SelfTestResult {
    /// Name of the test
    pub name: String,
    /// Whether the test passed
    pub passed: bool,
    /// Duration of the test in milliseconds
    pub duration_ms: u64,
    /// Output or error message
    pub message: Option<String>,
    /// Additional details (e.g., version info)
    pub details: HashMap<String, String>,
}

impl SelfTestResult {
    fn pass(name: impl Into<String>, duration: Duration) -> Self {
        Self {
            name: name.into(),
            passed: true,
            duration_ms: duration.as_millis() as u64,
            message: None,
            details: HashMap::new(),
        }
    }

    fn pass_with_message(
        name: impl Into<String>,
        duration: Duration,
        message: impl Into<String>,
    ) -> Self {
        Self {
            name: name.into(),
            passed: true,
            duration_ms: duration.as_millis() as u64,
            message: Some(message.into()),
            details: HashMap::new(),
        }
    }

    fn fail(name: impl Into<String>, duration: Duration, message: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            passed: false,
            duration_ms: duration.as_millis() as u64,
            message: Some(message.into()),
            details: HashMap::new(),
        }
    }

    fn skip(name: impl Into<String>, reason: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            passed: true, // Skipped tests don't fail
            duration_ms: 0,
            message: Some(format!("Skipped: {}", reason.into())),
            details: HashMap::new(),
        }
    }

    fn with_detail(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.details.insert(key.into(), value.into());
        self
    }
}

/// Complete self-test report
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SelfTestReport {
    /// Overall pass/fail status
    pub passed: bool,
    /// Total duration in milliseconds
    pub total_duration_ms: u64,
    /// Individual test results
    pub tests: Vec<SelfTestResult>,
    /// Summary counts
    pub summary: SelfTestSummary,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SelfTestSummary {
    pub total: usize,
    pub passed: usize,
    pub failed: usize,
    pub skipped: usize,
}

/// Run all self-tests and return a comprehensive report
pub async fn run_self_test() -> SelfTestReport {
    let overall_start = Instant::now();
    let mut tests = Vec::new();

    info!("Starting Agent Harbor self-test");

    // 1. Test core binaries (ah, ah-fs-snapshots-daemon, agentharborfs-fuse)
    tests.push(test_binary_execution("ah", &["--version"]).await);
    tests.push(test_binary_execution("ah-fs-snapshots-daemon", &["--help"]).await);
    tests.push(test_binary_execution("agentharborfs-fuse", &["--help"]).await);

    // 2. Test AI coding agents (codex, codex-acp, claude-code-acp)
    tests.push(test_binary_execution("codex", &["--version"]).await);
    tests.push(test_binary_execution("codex-acp", &["--version"]).await);
    tests.push(test_claude_code_acp().await);

    // 3. Test FUSE availability
    tests.push(test_fuse_availability().await);

    // 4. Test libseccomp availability (via sandbox quick test)
    tests.push(test_sandbox_quick().await);

    // 5. Test snapshot daemon connectivity (optional - only if daemon is running)
    tests.push(test_snapshot_daemon_connectivity().await);

    let total_duration = overall_start.elapsed();

    // Calculate summary
    let passed_count = tests
        .iter()
        .filter(|t| t.passed && t.message.as_ref().is_none_or(|m| !m.starts_with("Skipped")))
        .count();
    let skipped_count = tests
        .iter()
        .filter(|t| t.message.as_ref().is_some_and(|m| m.starts_with("Skipped")))
        .count();
    let failed_count = tests.iter().filter(|t| !t.passed).count();

    let all_passed = failed_count == 0;

    info!(
        passed = passed_count,
        failed = failed_count,
        skipped = skipped_count,
        duration_ms = total_duration.as_millis(),
        "Self-test completed"
    );

    SelfTestReport {
        passed: all_passed,
        total_duration_ms: total_duration.as_millis() as u64,
        tests,
        summary: SelfTestSummary {
            total: passed_count + failed_count + skipped_count,
            passed: passed_count,
            failed: failed_count,
            skipped: skipped_count,
        },
    }
}

/// Test that a binary can be executed with given arguments
async fn test_binary_execution(binary: &str, args: &[&str]) -> SelfTestResult {
    let start = Instant::now();
    let test_name = format!("{} execution", binary);

    debug!(binary = binary, args = ?args, "Testing binary execution");

    // Check if binary exists in PATH
    let binary_path = which::which(binary);
    if binary_path.is_err() {
        return SelfTestResult::skip(test_name, format!("{} not found in PATH", binary));
    }

    let binary_path = binary_path.unwrap();

    // Bounded: an installed binary (an agent's Node launcher, say) that never
    // answers fails this check instead of hanging the whole self-test.
    let mut command = Command::new(&binary_path);
    command.args(args);
    let result = ah_proc_contain::bounded_output::probe_output(
        command,
        crate::tool_probe::VERSION_PROBE_TIMEOUT,
    );

    let duration = start.elapsed();

    match result {
        Ok(output) => {
            if output.status.success() {
                let stdout = String::from_utf8_lossy(&output.stdout);
                let first_line = stdout.lines().next().unwrap_or("").trim();
                SelfTestResult::pass_with_message(&test_name, duration, first_line)
                    .with_detail("path", binary_path.display().to_string())
            } else {
                // Some tools exit non-zero for --help, that's OK if they produce output
                let stderr = String::from_utf8_lossy(&output.stderr);
                let stdout = String::from_utf8_lossy(&output.stdout);
                if !stdout.is_empty() || !stderr.is_empty() {
                    let msg = if !stdout.is_empty() {
                        stdout.lines().next().unwrap_or("").trim().to_string()
                    } else {
                        stderr.lines().next().unwrap_or("").trim().to_string()
                    };
                    SelfTestResult::pass_with_message(&test_name, duration, msg)
                        .with_detail("path", binary_path.display().to_string())
                        .with_detail("exit_code", output.status.code().unwrap_or(-1).to_string())
                } else {
                    SelfTestResult::fail(
                        &test_name,
                        duration,
                        format!("Exit code: {:?}", output.status.code()),
                    )
                }
            }
        }
        Err(e) => {
            let msg = if e.is_not_found() {
                format!("{} not found in PATH", binary)
            } else {
                format!("Failed to execute: {}", e)
            };
            SelfTestResult::fail(&test_name, duration, msg)
        }
    }
}

/// Test claude-code-acp specifically (requires Node.js)
async fn test_claude_code_acp() -> SelfTestResult {
    let start = Instant::now();
    let test_name = "claude-code-acp execution";

    debug!("Testing claude-code-acp (requires Node.js)");

    // First check if Node.js is available
    let mut node_probe = Command::new("node");
    node_probe.arg("--version");
    let node_version = match crate::tool_probe::probe_tool(node_probe) {
        Some(output) if output.status.success() => {
            Some(String::from_utf8_lossy(&output.stdout).trim().to_string())
        }
        _ => None,
    };

    if node_version.is_none() {
        return SelfTestResult::fail(
            test_name,
            start.elapsed(),
            "Node.js not found - required for claude-code-acp",
        );
    }

    // Check if claude-code-acp is in PATH
    let claude_code_path = which::which("claude-code-acp");
    if claude_code_path.is_err() {
        return SelfTestResult::skip(test_name, "claude-code-acp not found in PATH");
    }

    let claude_code_path = claude_code_path.unwrap();

    // Try to run it with --version
    let mut command = Command::new(&claude_code_path);
    command.arg("--version");
    let result = ah_proc_contain::bounded_output::probe_output(
        command,
        crate::tool_probe::VERSION_PROBE_TIMEOUT,
    );

    let duration = start.elapsed();

    match result {
        Ok(output) => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);

            // claude-code-acp may exit with non-zero but still produce version
            if !stdout.is_empty() || !stderr.is_empty() {
                let version_line = stdout.lines().chain(stderr.lines()).next().unwrap_or("").trim();
                SelfTestResult::pass_with_message(test_name, duration, version_line)
                    .with_detail("node_version", node_version.unwrap_or_default())
                    .with_detail("path", claude_code_path.display().to_string())
            } else if output.status.success() {
                SelfTestResult::pass(test_name, duration)
                    .with_detail("node_version", node_version.unwrap_or_default())
                    .with_detail("path", claude_code_path.display().to_string())
            } else {
                SelfTestResult::fail(
                    test_name,
                    duration,
                    format!("Exit code: {:?}, no output", output.status.code()),
                )
            }
        }
        Err(e) => SelfTestResult::fail(test_name, duration, format!("Failed to execute: {}", e)),
    }
}

/// Test FUSE availability (fusermount3)
async fn test_fuse_availability() -> SelfTestResult {
    let start = Instant::now();
    let test_name = "FUSE availability";

    debug!("Testing FUSE availability");

    // Check for fusermount3 (FUSE3) first, then fusermount (FUSE2)
    let fusermount = which::which("fusermount3").or_else(|_| which::which("fusermount"));

    let duration = start.elapsed();

    match fusermount {
        Ok(path) => {
            // Try to get version
            let mut probe = Command::new(&path);
            probe.arg("-V");
            let version = crate::tool_probe::probe_tool(probe).and_then(|o| {
                let out = String::from_utf8_lossy(&o.stdout);
                let err = String::from_utf8_lossy(&o.stderr);
                let combined = format!("{}{}", out, err);
                combined.lines().next().map(|s| s.trim().to_string())
            });

            let mut result = SelfTestResult::pass_with_message(
                test_name,
                duration,
                version.unwrap_or_else(|| "fusermount available".to_string()),
            );
            result.details.insert("path".to_string(), path.display().to_string());
            result
        }
        Err(_) => SelfTestResult::fail(
            test_name,
            duration,
            "fusermount3/fusermount not found - FUSE not available",
        ),
    }
}

/// Quick sandbox smoke test
/// Verifies that the sandbox can spawn a simple process
async fn test_sandbox_quick() -> SelfTestResult {
    let start = Instant::now();
    let test_name = "sandbox smoke test";

    debug!("Running sandbox smoke test");

    // Resolve the path to the running `ah` so the smoke test re-invokes the
    // same binary, not whatever happens to be on the system PATH.
    let ah_path = match std::env::current_exe() {
        Ok(path) => path,
        Err(err) => {
            return SelfTestResult::skip(
                test_name,
                format!("could not resolve current_exe(): {err}"),
            );
        }
    };

    // Try a minimal sandbox run with /bin/true or echo
    // This tests that libseccomp works and namespaces can be created
    let result = Command::new(&ah_path).args(["sandbox", "--", "true"]).reliable_output();

    let duration = start.elapsed();

    match result {
        Ok(output) => {
            if output.status.success() {
                SelfTestResult::pass_with_message(
                    test_name,
                    duration,
                    "Sandbox executed successfully",
                )
            } else {
                let stderr = String::from_utf8_lossy(&output.stderr);
                let error_line = failure_reason(&stderr);

                // Some sandbox failures are expected in certain environments
                if stderr.contains("permission denied")
                    || stderr.contains("Operation not permitted")
                {
                    SelfTestResult::fail(
                        test_name,
                        duration,
                        format!(
                            "Sandbox permission error: {} (may need CAP_SYS_ADMIN or unprivileged user namespaces)",
                            error_line
                        ),
                    )
                } else {
                    SelfTestResult::fail(test_name, duration, error_line)
                }
            }
        }
        Err(e) => SelfTestResult::fail(test_name, duration, format!("Failed to execute: {}", e)),
    }
}

/// Why `ah sandbox` failed, from its standard error, where its log and its
/// warnings come too: the first line that is an error of `ah` or of the
/// sandbox's setup, else the first that is not a warning.
fn failure_reason(stderr: &str) -> &str {
    let setup = "agent-harbor sandbox: ";
    let not_a_warning = |line: &&str| {
        !line.is_empty() && !line.strip_prefix(setup).unwrap_or(line).starts_with("warning: ")
    };
    let mut lines = stderr.lines().map(str::trim).filter(not_a_warning);
    lines
        .clone()
        .find(|line| line.starts_with("Error: ") || line.starts_with(setup))
        .or_else(|| lines.next())
        .unwrap_or("Unknown error")
}

/// Test snapshot daemon connectivity (optional)
async fn test_snapshot_daemon_connectivity() -> SelfTestResult {
    let start = Instant::now();
    let test_name = "snapshot daemon connectivity";

    debug!("Testing snapshot daemon connectivity");

    // Check for the daemon socket
    let socket_path = dirs::runtime_dir()
        .or_else(|| Some(std::path::PathBuf::from("/tmp")))
        .map(|d| d.join("ah-fs-snapshots-daemon.sock"));

    let duration = start.elapsed();

    if let Some(socket) = socket_path {
        if socket.exists() {
            // Socket exists, daemon might be running
            // TODO: Actually try to connect and ping
            SelfTestResult::pass_with_message(test_name, duration, "Daemon socket found")
                .with_detail("socket_path", socket.display().to_string())
        } else {
            // Socket doesn't exist - daemon not running, which is OK
            SelfTestResult::skip(test_name, "Daemon not running (socket not found)")
        }
    } else {
        SelfTestResult::skip(test_name, "Could not determine runtime directory")
    }
}

/// Format human-readable self-test output
pub fn format_human_readable(report: &SelfTestReport) -> String {
    use std::fmt::Write;
    let mut output = String::new();

    writeln!(output, "Agent Harbor Self-Test").unwrap();
    writeln!(output, "======================").unwrap();
    writeln!(output).unwrap();

    for test in &report.tests {
        let status = if test.passed {
            if test.message.as_ref().is_some_and(|m| m.starts_with("Skipped")) {
                "SKIP"
            } else {
                " OK "
            }
        } else {
            "FAIL"
        };

        let status_colored = match status {
            " OK " => format!("\x1b[32m{}\x1b[0m", status), // Green
            "SKIP" => format!("\x1b[33m{}\x1b[0m", status), // Yellow
            "FAIL" => format!("\x1b[31m{}\x1b[0m", status), // Red
            _ => status.to_string(),
        };

        write!(output, "[{}] {}", status_colored, test.name).unwrap();

        if let Some(msg) = &test.message {
            if !msg.starts_with("Skipped") {
                writeln!(output, ": {}", msg).unwrap();
            } else {
                writeln!(output, " ({})", msg).unwrap();
            }
        } else {
            writeln!(output).unwrap();
        }
    }

    writeln!(output).unwrap();
    writeln!(
        output,
        "Summary: {} passed, {} failed, {} skipped ({}ms)",
        report.summary.passed,
        report.summary.failed,
        report.summary.skipped,
        report.total_duration_ms
    )
    .unwrap();

    if report.passed {
        writeln!(output).unwrap();
        writeln!(output, "\x1b[32mAll tests passed!\x1b[0m").unwrap();
    } else {
        writeln!(output).unwrap();
        writeln!(
            output,
            "\x1b[31mSome tests failed. Check the output above for details.\x1b[0m"
        )
        .unwrap();
    }

    output
}

#[cfg(test)]
mod failure_reason_tests {
    use super::failure_reason;

    // Falsifying mutation: take the first line, whatever it is.
    #[test]
    fn the_reason_is_neither_a_warning_nor_the_log() {
        let before = "warning: made-up limits\n\nmade-up time  INFO started\n\
                      agent-harbor sandbox: warning: a made-up copy\n";
        for reason in [
            "Error: the made-up reason",
            "agent-harbor sandbox: the made-up reason",
        ] {
            assert_eq!(failure_reason(&format!("{before}{reason}\nmore\n")), reason);
        }
        assert_eq!(failure_reason("warning: a\nmade-up\n"), "made-up");
        assert_eq!(failure_reason("warning: made-up limits\n"), "Unknown error");
    }
}
