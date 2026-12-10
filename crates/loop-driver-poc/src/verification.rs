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
    /// Whether the captured test command ran and exited with success.
    ///
    /// Always `false` when `tests_run` is `false`: a run whose tests did not
    /// run has not passed them.
    pub tests_passed: bool,

    /// Whether a test command was captured when the run started and was run.
    ///
    /// `false` means the tests were not run (no `AGENTS.md`, or no test
    /// command in it, when the run started). Results recorded before this
    /// field existed deserialize as not run.
    #[serde(default)]
    pub tests_run: bool,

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

/// Read the test command the workspace's `AGENTS.md` names.
///
/// Call this when the run starts, before the agent is launched, and hand the
/// result to [`Verifier::new`]: the agent can edit or delete `AGENTS.md`, so
/// reading it after the agent finished would let the agent choose (or remove)
/// the command that verifies its own work
/// (`IMPLEMENTATION_SUMMARY.md` § "Automatic Verification").
///
/// Returns `Ok(None)` when there is no `AGENTS.md` or no recognised test
/// command in it; the tests are then reported as not run.
pub fn read_test_command(workspace_dir: &Path) -> Result<Option<String>> {
    let agents_md = workspace_dir.join("AGENTS.md");

    if !agents_md.exists() {
        tracing::debug!("No AGENTS.md found when the run started");
        return Ok(None);
    }

    let content = std::fs::read_to_string(&agents_md).context("Failed to read AGENTS.md")?;
    Ok(Verifier::extract_test_command(&content))
}

/// Verifier for agent workspace changes.
pub struct Verifier {
    workspace_dir: std::path::PathBuf,

    /// Test command captured from `AGENTS.md` before the agent was launched
    /// (see [`read_test_command`]); `None` means the tests are not run.
    test_command: Option<String>,
}

impl Verifier {
    /// Create a new verifier for the given workspace.
    ///
    /// `test_command` is the command [`read_test_command`] returned when the
    /// run started, before the agent was launched.
    pub fn new(workspace_dir: &Path, test_command: Option<String>) -> Self {
        Self {
            workspace_dir: workspace_dir.to_path_buf(),
            test_command,
        }
    }

    /// Run all verification checks.
    ///
    /// This includes:
    /// 1. Running the test command captured when the run started (if any)
    /// 2. Checking expected files exist
    /// 3. Validating status file structure (if present)
    pub fn verify(&self) -> Result<VerificationResults> {
        let (tests_run, tests_passed, test_output) = self.run_tests()?;
        let (expected_files_exist, missing_files) = self.check_expected_files();
        let (status_file_valid, status_file_details) = self.validate_status_file();

        Ok(VerificationResults {
            tests_passed,
            tests_run,
            test_output,
            expected_files_exist,
            missing_files,
            status_file_valid,
            status_file_details,
        })
    }

    /// Run the test command captured when the run started.
    ///
    /// Does not read `AGENTS.md`: the command was captured before the agent
    /// was launched. Returns (run, passed, output); with no captured command
    /// the tests are not run, and not run is never passed.
    fn run_tests(&self) -> Result<(bool, bool, String)> {
        let Some(cmd) = self.test_command.as_deref() else {
            tracing::warn!("No test command in AGENTS.md when the run started; tests not run");
            return Ok((
                false,
                false,
                "Tests not run: no AGENTS.md, or no test command in it, when the run started"
                    .to_string(),
            ));
        };

        tracing::info!(command = %cmd, "Running test command captured from AGENTS.md");

        // Parse the command (simple space-splitting for now)
        let parts: Vec<&str> = cmd.split_whitespace().collect();
        if parts.is_empty() {
            tracing::warn!("Empty test command in AGENTS.md; tests not run");
            return Ok((
                false,
                false,
                "Tests not run: empty test command".to_string(),
            ));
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

        Ok((true, passed, combined_output))
    }

    /// Extract test command from AGENTS.md content.
    ///
    /// Looks for common patterns and code blocks containing test commands.
    fn extract_test_command(content: &str) -> Option<String> {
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
        let verifier = Verifier::new(tmp.path(), None);

        let results = verifier.verify().unwrap();

        // No test command was captured: tests not run, so not passed
        assert!(!results.tests_run);
        assert!(!results.tests_passed);
        assert!(!results.expected_files_exist);
        assert!(results.status_file_valid);
    }

    /// A workspace with no test command has not been verified: its tests are
    /// reported as not passed, so the run cannot exit with success on them.
    /// (`IMPLEMENTATION_SUMMARY.md`, "Automatic Verification".)
    #[test]
    fn a_workspace_without_a_test_command_is_not_reported_as_passed() {
        // Control: an AGENTS.md naming a command that fails (`cargo test` with
        // no Cargo.toml) is not passed today.
        let with_command = TempDir::new().unwrap();
        fs::write(
            with_command.path().join("AGENTS.md"),
            "# Testing\n\nRun `cargo test`\n",
        )
        .unwrap();
        let captured = read_test_command(with_command.path()).unwrap();
        let control = Verifier::new(with_command.path(), captured).verify().unwrap();
        assert!(
            !control.tests_passed,
            "a failing test command must not pass"
        );

        let empty = TempDir::new().unwrap();
        let captured = read_test_command(empty.path()).unwrap();
        let results = Verifier::new(empty.path(), captured).verify().unwrap();
        assert!(
            !results.tests_passed,
            "no AGENTS.md means no tests ran, got passed: {}",
            results.test_output
        );
        assert!(!results.tests_run, "no AGENTS.md: tests reported as run");

        // An AGENTS.md that names no recognised test command, and an empty
        // one, are not passed either.
        for content in ["# Project\n\nNo commands here.\n", ""] {
            let no_command = TempDir::new().unwrap();
            fs::write(no_command.path().join("AGENTS.md"), content).unwrap();
            let captured = read_test_command(no_command.path()).unwrap();
            let results = Verifier::new(no_command.path(), captured).verify().unwrap();
            assert!(
                !results.tests_passed && !results.tests_run,
                "AGENTS.md {content:?} names no test command, got run={} passed={}: {}",
                results.tests_run,
                results.tests_passed,
                results.test_output
            );
        }
    }

    /// The command is the one `AGENTS.md` named when the run started: an edit
    /// the agent makes to `AGENTS.md` afterwards does not change what
    /// verification runs. (`IMPLEMENTATION_SUMMARY.md`, "Automatic
    /// Verification".)
    #[test]
    fn an_agents_md_rewritten_after_the_start_does_not_change_the_command() {
        let tmp = TempDir::new().unwrap();
        // `make test` fails and prints a marker; `make test-passes` passes.
        fs::write(
            tmp.path().join("Makefile"),
            "test:\n\t@echo captured-command-ran; exit 1\ntest-passes:\n\t@true\n",
        )
        .unwrap();
        // Captured at the start: the failing `make test`.
        fs::write(
            tmp.path().join("AGENTS.md"),
            "# Testing\n\nRun `make test`\n",
        )
        .unwrap();
        let verifier = Verifier::new(tmp.path(), read_test_command(tmp.path()).unwrap());

        // The agent then rewrites AGENTS.md to name the passing command.
        fs::write(
            tmp.path().join("AGENTS.md"),
            "# Testing\n\nRun `make test-passes`\n",
        )
        .unwrap();

        let results = verifier.verify().unwrap();
        assert!(results.tests_run, "the captured command did not run");
        assert!(
            !results.tests_passed,
            "the rewritten (passing) command ran instead of the captured one: {}",
            results.test_output
        );
        assert!(
            results.test_output.contains("captured-command-ran"),
            "output is not from the captured `make test`: {}",
            results.test_output
        );
    }

    /// Tests verifier detects workspace with README and tests directory.
    #[test]
    fn test_verifier_with_readme() {
        let tmp = TempDir::new().unwrap();
        fs::write(tmp.path().join("README.md"), "# Test\n").unwrap();
        fs::create_dir(tmp.path().join("tests")).unwrap();

        let verifier = Verifier::new(tmp.path(), None);
        let results = verifier.verify().unwrap();

        assert!(results.expected_files_exist);
    }

    /// Verifies test command extraction from README content patterns.
    #[test]
    fn test_extract_test_command() {
        let content = "# Testing\n\nRun tests with:\n\npytest tests/\n";
        assert_eq!(
            Verifier::extract_test_command(content),
            Some("pytest tests/".to_string())
        );

        let content2 = "# Project\n\nUse `cargo test` to run tests.\n";
        assert_eq!(
            Verifier::extract_test_command(content2),
            Some("cargo test".to_string())
        );
    }
}
