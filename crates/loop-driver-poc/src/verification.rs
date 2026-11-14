// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Automatic verification of agent work.
//!
//! This module handles post-task verification including running tests,
//! checking expected files, and validating status file structure.

use ah_process_output::ReliableOutput;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::process::Command;

/// Results from automatic verification.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerificationResults {
    /// Whether tests passed
    pub tests_passed: bool,

    /// Test output (stdout + stderr)
    pub test_output: String,

    /// Whether expected files exist
    pub expected_files_exist: bool,

    /// List of missing files (if any)
    pub missing_files: Vec<String>,

    /// Whether status file is valid (if present)
    pub status_file_valid: bool,

    /// Status file validation details
    pub status_file_details: Option<String>,
}

/// Verifier for agent workspace changes.
pub struct Verifier {
    workspace_dir: std::path::PathBuf,
}

impl Verifier {
    /// Create a new verifier for the given workspace.
    pub fn new(workspace_dir: &Path) -> Self {
        Self {
            workspace_dir: workspace_dir.to_path_buf(),
        }
    }

    /// Run all verification checks.
    ///
    /// This includes:
    /// 1. Running tests (if test command specified in AGENTS.md)
    /// 2. Checking expected files exist
    /// 3. Validating status file structure (if present)
    pub fn verify(&self) -> Result<VerificationResults> {
        let (tests_passed, test_output) = self.run_tests()?;
        let (expected_files_exist, missing_files) = self.check_expected_files();
        let (status_file_valid, status_file_details) = self.validate_status_file();

        Ok(VerificationResults {
            tests_passed,
            test_output,
            expected_files_exist,
            missing_files,
            status_file_valid,
            status_file_details,
        })
    }

    /// Run tests using command from AGENTS.md.
    ///
    /// Looks for AGENTS.md in the workspace and extracts test command.
    /// Returns (passed, output).
    fn run_tests(&self) -> Result<(bool, String)> {
        let agents_md = self.workspace_dir.join("AGENTS.md");

        if !agents_md.exists() {
            tracing::debug!("No AGENTS.md found, skipping test execution");
            return Ok((true, "No AGENTS.md found - no tests to run".to_string()));
        }

        // Read AGENTS.md and look for test command
        let content = std::fs::read_to_string(&agents_md).context("Failed to read AGENTS.md")?;

        // Look for patterns like:
        // - "pytest" or "pytest tests/"
        // - "cargo test"
        // - "just test"
        // - Any command in a code block after "test" or "testing" heading
        let test_command = self.extract_test_command(&content);

        if let Some(cmd) = test_command {
            tracing::info!(command = %cmd, "Running test command from AGENTS.md");

            // Parse the command (simple space-splitting for now)
            let parts: Vec<&str> = cmd.split_whitespace().collect();
            if parts.is_empty() {
                return Ok((true, "Empty test command".to_string()));
            }

            let output = Command::new(parts[0])
                .args(&parts[1..])
                .current_dir(&self.workspace_dir)
                .reliable_output()
                .context("Failed to run test command")?;

            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            let combined_output = format!("STDOUT:\n{}\n\nSTDERR:\n{}", stdout, stderr);

            let passed = output.status.success();

            tracing::info!(
                passed = passed,
                exit_code = ?output.status.code(),
                "Test command completed"
            );

            Ok((passed, combined_output))
        } else {
            tracing::debug!("No test command found in AGENTS.md");
            Ok((true, "No test command found in AGENTS.md".to_string()))
        }
    }

    /// Extract test command from AGENTS.md content.
    ///
    /// Looks for common patterns and code blocks containing test commands.
    fn extract_test_command(&self, content: &str) -> Option<String> {
        // Simple heuristic: look for common test commands
        let common_commands = ["pytest", "cargo test", "just test", "npm test", "make test"];

        for line in content.lines() {
            let trimmed = line.trim();

            // Check if line contains a command in backticks
            for cmd in &common_commands {
                if let Some(start_idx) = trimmed.find(&format!("`{}", cmd)) {
                    // Found command in backticks
                    let after_backtick = &trimmed[start_idx + 1..];
                    if let Some(end_idx) = after_backtick.find('`') {
                        let command = &after_backtick[..end_idx];
                        return Some(command.to_string());
                    }
                }

                // Also check if line starts directly with command (no backticks)
                if trimmed.starts_with(cmd) && !trimmed.starts_with('#') {
                    return Some(trimmed.to_string());
                }
            }
        }

        // Also look for code blocks after "test" headings
        let lines: Vec<&str> = content.lines().collect();
        for (i, line) in lines.iter().enumerate() {
            if line.to_lowercase().contains("test") && line.starts_with('#') {
                // Look for code block in next few lines
                for next_line in lines.iter().skip(i + 1).take(10) {
                    let trimmed = next_line.trim();
                    if trimmed.starts_with("```") {
                        // Skip the opening ```
                        continue;
                    }
                    if trimmed.is_empty() || trimmed.starts_with('#') {
                        continue;
                    }
                    // Check if this looks like a command
                    for cmd in &common_commands {
                        if trimmed.starts_with(cmd) {
                            return Some(trimmed.to_string());
                        }
                    }
                }
            }
        }

        None
    }

    /// Check that expected files exist.
    ///
    /// For this PoC, we just check for common expected files:
    /// - README.md or AGENTS.md
    /// - Test directory (tests/, test/)
    ///
    /// Returns (all_exist, missing_files).
    fn check_expected_files(&self) -> (bool, Vec<String>) {
        let mut missing = Vec::new();

        // Check for documentation
        let readme_path = self.workspace_dir.join("README.md");
        let agents_md_path = self.workspace_dir.join("AGENTS.md");
        let has_readme = readme_path.exists();
        let has_agents_md = agents_md_path.exists();

        if !has_readme && !has_agents_md {
            missing.push("README.md or AGENTS.md".to_string());
        }

        // Check for test directory
        let tests_path = self.workspace_dir.join("tests");
        let test_path = self.workspace_dir.join("test");
        let has_tests_dir = tests_path.exists() || test_path.exists();

        if !has_tests_dir {
            missing.push("tests/ or test/ directory".to_string());
        }

        let all_exist = missing.is_empty();
        (all_exist, missing)
    }

    /// Validate status file structure.
    ///
    /// Looks for *.status.org or *.status.md files and validates structure.
    /// Returns (valid, details).
    fn validate_status_file(&self) -> (bool, Option<String>) {
        // Look for status files
        let status_files: Vec<_> = std::fs::read_dir(&self.workspace_dir)
            .ok()
            .map(|entries| {
                entries
                    .filter_map(Result::ok)
                    .filter(|e| {
                        e.path()
                            .file_name()
                            .and_then(|n| n.to_str())
                            .map(|n| n.ends_with(".status.org") || n.ends_with(".status.md"))
                            .unwrap_or(false)
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();

        if status_files.is_empty() {
            return (
                true,
                Some("No status file found (not required)".to_string()),
            );
        }

        // Validate the first status file found
        if let Some(status_file) = status_files.first() {
            match std::fs::read_to_string(status_file.path()) {
                Ok(content) => {
                    // Basic validation: check for milestone markers
                    let has_milestones = content.contains("M0") || content.contains("Milestone");
                    let has_status_markers = content.contains("TODO")
                        || content.contains("DONE")
                        || content.contains("IN_PROGRESS")
                        || content.contains("[ ]")
                        || content.contains("[x]");

                    if has_milestones && has_status_markers {
                        (
                            true,
                            Some(format!(
                                "Status file '{}' is valid",
                                status_file.path().display()
                            )),
                        )
                    } else {
                        (
                            false,
                            Some(format!(
                                "Status file '{}' missing milestones or status markers",
                                status_file.path().display()
                            )),
                        )
                    }
                }
                Err(e) => (
                    false,
                    Some(format!(
                        "Failed to read status file '{}': {}",
                        status_file.path().display(),
                        e
                    )),
                ),
            }
        } else {
            (true, Some("No status file to validate".to_string()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    /// Tests verifier handles empty workspace with no tests or files.
    #[test]
    fn test_verifier_no_workspace() {
        let tmp = TempDir::new().unwrap();
        let verifier = Verifier::new(tmp.path());

        let results = verifier.verify().unwrap();

        // Should succeed with no tests/files
        assert!(!results.expected_files_exist);
        assert!(results.status_file_valid);
    }

    /// Tests verifier detects workspace with README and tests directory.
    #[test]
    fn test_verifier_with_readme() {
        let tmp = TempDir::new().unwrap();
        fs::write(tmp.path().join("README.md"), "# Test\n").unwrap();
        fs::create_dir(tmp.path().join("tests")).unwrap();

        let verifier = Verifier::new(tmp.path());
        let results = verifier.verify().unwrap();

        assert!(results.expected_files_exist);
    }

    /// Verifies test command extraction from README content patterns.
    #[test]
    fn test_extract_test_command() {
        let verifier = Verifier::new(Path::new("/tmp"));

        let content = "# Testing\n\nRun tests with:\n\npytest tests/\n";
        assert_eq!(
            verifier.extract_test_command(content),
            Some("pytest tests/".to_string())
        );

        let content2 = "# Project\n\nUse `cargo test` to run tests.\n";
        assert_eq!(
            verifier.extract_test_command(content2),
            Some("cargo test".to_string())
        );
    }
}
