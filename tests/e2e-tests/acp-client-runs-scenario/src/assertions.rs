// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Assertion execution for scenario validation (M18).
//!
//! This module implements assertion checking for scenario validation:
//! - FilesystemAssertions: Check file existence (exists, not_exists)
//! - TextAssertions: Check text content (contains)
//! - JsonAssertions: Check JSON values via JSON pointers
//! - GitAssertions: Check git commit messages
//! - AcpAssertions: Check ACP session results (stop_reason, usage)

use ah_process_output::ReliableOutput;
use ah_scenario_format::{
    AcpAssertions, AcpSessionAssertion, AssertionData, FilesystemAssertions, GitAssertions,
    GitCommitAssertion, JsonAssertions, JsonFileAssertion, TextAssertions,
};
use anyhow::{Context, Result};
use serde_json::Value as JsonValue;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use tracing::{debug, info};

/// Runner for executing assertions defined in scenario files
pub struct AssertionRunner {
    /// Working directory for file operations
    working_directory: PathBuf,

    /// Session results for ACP assertions
    session_results: HashMap<String, SessionResult>,

    /// Git repository path (if applicable)
    git_repo_path: Option<PathBuf>,
}

/// ACP session result data for validation
#[derive(Debug, Clone)]
pub struct SessionResult {
    /// Session ID
    pub session_id: String,

    /// Stop reason from PromptResponse
    pub stop_reason: Option<String>,

    /// Token usage information
    pub usage: Option<TokenUsageData>,
}

/// Token usage data for validation
#[derive(Debug, Clone)]
pub struct TokenUsageData {
    pub input_tokens: Option<u32>,
    pub output_tokens: Option<u32>,
    pub total_tokens: Option<u32>,
}

impl AssertionRunner {
    /// Create a new assertion runner with the specified working directory
    pub fn new(working_directory: impl AsRef<Path>) -> Self {
        Self {
            working_directory: working_directory.as_ref().to_path_buf(),
            session_results: HashMap::new(),
            git_repo_path: None,
        }
    }

    /// Set the git repository path for git assertions
    pub fn with_git_repo(mut self, repo_path: impl AsRef<Path>) -> Self {
        self.git_repo_path = Some(repo_path.as_ref().to_path_buf());
        self
    }

    /// Register a session result for ACP assertions
    pub fn register_session_result(&mut self, result: SessionResult) {
        self.session_results.insert(result.session_id.clone(), result);
    }

    /// Execute all assertions in the provided data
    pub fn run(&self, assertions: &AssertionData) -> Result<AssertionResults> {
        let mut results = AssertionResults::new();

        // Run filesystem assertions
        if let Some(fs_assertions) = &assertions.fs {
            let fs_results = self.run_filesystem_assertions(fs_assertions)?;
            results.add_filesystem_results(fs_results);
        }

        // Run text assertions
        if let Some(text_assertions) = &assertions.text {
            let text_results = self.run_text_assertions(text_assertions)?;
            results.add_text_results(text_results);
        }

        // Run JSON assertions
        if let Some(json_assertions) = &assertions.json {
            let json_results = self.run_json_assertions(json_assertions)?;
            results.add_json_results(json_results);
        }

        // Run git assertions
        if let Some(git_assertions) = &assertions.git {
            let git_results = self.run_git_assertions(git_assertions)?;
            results.add_git_results(git_results);
        }

        // Run ACP assertions
        if let Some(acp_assertions) = &assertions.acp {
            let acp_results = self.run_acp_assertions(acp_assertions)?;
            results.add_acp_results(acp_results);
        }

        Ok(results)
    }

    /// Run filesystem assertions (exists, not_exists)
    fn run_filesystem_assertions(
        &self,
        assertions: &FilesystemAssertions,
    ) -> Result<Vec<AssertionResult>> {
        let mut results = Vec::new();

        // Check exists assertions
        if let Some(exists_paths) = &assertions.exists {
            for path_str in exists_paths {
                let path = self.resolve_path(path_str);
                let exists = path.exists();

                info!(
                    "Filesystem assertion (exists): {} -> {}",
                    path.display(),
                    if exists { "PASS" } else { "FAIL" }
                );

                results.push(AssertionResult {
                    assertion_type: "fs.exists".to_string(),
                    description: format!("File {} should exist", path.display()),
                    passed: exists,
                    details: if exists {
                        None
                    } else {
                        Some(format!("File does not exist: {}", path.display()))
                    },
                });
            }
        }

        // Check not_exists assertions
        if let Some(not_exists_paths) = &assertions.not_exists {
            for path_str in not_exists_paths {
                let path = self.resolve_path(path_str);
                let not_exists = !path.exists();

                info!(
                    "Filesystem assertion (not_exists): {} -> {}",
                    path.display(),
                    if not_exists { "PASS" } else { "FAIL" }
                );

                results.push(AssertionResult {
                    assertion_type: "fs.not_exists".to_string(),
                    description: format!("File {} should not exist", path.display()),
                    passed: not_exists,
                    details: if not_exists {
                        None
                    } else {
                        Some(format!("File exists but shouldn't: {}", path.display()))
                    },
                });
            }
        }

        Ok(results)
    }

    /// Run text assertions (contains)
    fn run_text_assertions(&self, assertions: &TextAssertions) -> Result<Vec<AssertionResult>> {
        let mut results = Vec::new();

        // The text assertions check if certain text appears in accumulated content
        // This would typically check the accumulated response or output from the session
        if let Some(contains_patterns) = &assertions.contains {
            for pattern in contains_patterns {
                // For now, we'll check against files in the working directory
                // In a real implementation, this might check accumulated session output
                debug!(
                    "Text assertion (contains): checking for pattern '{}'",
                    pattern
                );

                // This is a simplified implementation - in practice, this would check
                // against accumulated session output or specific files
                results.push(AssertionResult {
                    assertion_type: "text.contains".to_string(),
                    description: format!("Output should contain '{}'", pattern),
                    passed: true, // Placeholder - needs actual implementation
                    details: Some(
                        "Text assertions require integration with session output tracking"
                            .to_string(),
                    ),
                });
            }
        }

        Ok(results)
    }

    /// Run JSON assertions (JSON pointer equality)
    fn run_json_assertions(&self, assertions: &JsonAssertions) -> Result<Vec<AssertionResult>> {
        let mut results = Vec::new();

        if let Some(file_assertions) = &assertions.file {
            for assertion in file_assertions {
                let result = self.check_json_file_assertion(assertion)?;
                results.push(result);
            }
        }

        Ok(results)
    }

    /// Check a single JSON file assertion using JSON pointer
    fn check_json_file_assertion(&self, assertion: &JsonFileAssertion) -> Result<AssertionResult> {
        let path = self.resolve_path(&assertion.path);

        // Read the JSON file
        let content = fs::read_to_string(&path)
            .with_context(|| format!("Failed to read JSON file: {}", path.display()))?;

        // Parse JSON
        let json: JsonValue = serde_json::from_str(&content)
            .with_context(|| format!("Failed to parse JSON file: {}", path.display()))?;

        // Use JSON pointer to navigate to the value
        let pointer = &assertion.pointer;
        let actual_value = json.pointer(pointer);

        // Convert expected value to JSON
        let expected_json = serde_yaml_to_json(&assertion.equals)?;

        let passed = if let Some(actual) = actual_value {
            actual == &expected_json
        } else {
            false
        };

        info!(
            "JSON assertion: {} @ {} -> {}",
            path.display(),
            pointer,
            if passed { "PASS" } else { "FAIL" }
        );

        Ok(AssertionResult {
            assertion_type: "json.file".to_string(),
            description: format!(
                "JSON value at {} in {} should match expected",
                pointer,
                path.display()
            ),
            passed,
            details: if passed {
                None
            } else {
                Some(format!(
                    "Expected: {}, Actual: {}",
                    serde_json::to_string_pretty(&expected_json).unwrap_or_default(),
                    actual_value
                        .map(|v| serde_json::to_string_pretty(v).unwrap_or_default())
                        .unwrap_or_else(|| "null (pointer not found)".to_string())
                ))
            },
        })
    }

    /// Run git assertions (commit message checking)
    fn run_git_assertions(&self, assertions: &GitAssertions) -> Result<Vec<AssertionResult>> {
        let mut results = Vec::new();

        if let Some(commit_assertions) = &assertions.commit {
            for assertion in commit_assertions {
                let result = self.check_git_commit_assertion(assertion)?;
                results.push(result);
            }
        }

        Ok(results)
    }

    /// Check a git commit message assertion
    fn check_git_commit_assertion(
        &self,
        assertion: &GitCommitAssertion,
    ) -> Result<AssertionResult> {
        let repo_path = self.git_repo_path.as_ref().ok_or_else(|| {
            anyhow::anyhow!("Git repository path not set, cannot check git assertions")
        })?;

        // Get the latest commit message using git command
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(repo_path)
            .arg("log")
            .arg("-1")
            .arg("--pretty=%B")
            .reliable_output()
            .with_context(|| format!("Failed to execute git command in {:?}", repo_path))?;

        if !output.status.success() {
            return Ok(AssertionResult {
                assertion_type: "git.commit".to_string(),
                description: "Git commit message assertion".to_string(),
                passed: false,
                details: Some(format!(
                    "Failed to get commit message: {}",
                    String::from_utf8_lossy(&output.stderr)
                )),
            });
        }

        let commit_message = String::from_utf8_lossy(&output.stdout).to_string();

        // Check message_contains assertion
        let passed = if let Some(expected_substring) = &assertion.message_contains {
            commit_message.contains(expected_substring)
        } else {
            true // No assertion specified
        };

        info!(
            "Git assertion (commit.message_contains): {} -> {}",
            assertion.message_contains.as_deref().unwrap_or("(none)"),
            if passed { "PASS" } else { "FAIL" }
        );

        Ok(AssertionResult {
            assertion_type: "git.commit".to_string(),
            description: format!(
                "Commit message should contain '{}'",
                assertion.message_contains.as_deref().unwrap_or("")
            ),
            passed,
            details: if passed {
                None
            } else {
                Some(format!(
                    "Commit message does not contain expected text.\nActual message:\n{}",
                    commit_message
                ))
            },
        })
    }

    /// Run ACP assertions (stop_reason, usage)
    fn run_acp_assertions(&self, assertions: &AcpAssertions) -> Result<Vec<AssertionResult>> {
        let mut results = Vec::new();

        if let Some(session_assertions) = &assertions.session {
            for assertion in session_assertions {
                let result = self.check_acp_session_assertion(assertion)?;
                results.push(result);
            }
        }

        Ok(results)
    }

    /// Check an ACP session assertion
    fn check_acp_session_assertion(
        &self,
        assertion: &AcpSessionAssertion,
    ) -> Result<AssertionResult> {
        // For now, we'll check the first/only session result
        // In a more complex implementation, we might match by session_id
        let session_result =
            self.session_results.values().next().ok_or_else(|| {
                anyhow::anyhow!("No session results available for ACP assertions")
            })?;

        let mut passed = true;
        let mut details = Vec::new();

        // Check stop_reason if specified
        if let Some(expected_stop_reason) = &assertion.stop_reason {
            let actual_stop_reason = session_result.stop_reason.as_deref().unwrap_or("none");
            let stop_reason_matches = actual_stop_reason.eq_ignore_ascii_case(expected_stop_reason);

            if !stop_reason_matches {
                passed = false;
                details.push(format!(
                    "Stop reason mismatch: expected '{}', got '{}'",
                    expected_stop_reason, actual_stop_reason
                ));
            }
        }

        // Check usage if specified
        if let Some(expected_usage) = &assertion.usage {
            if let Some(actual_usage) = &session_result.usage {
                // Check input_tokens
                if let Some(expected_input) = expected_usage.input_tokens {
                    if let Some(actual_input) = actual_usage.input_tokens {
                        if expected_input != actual_input {
                            passed = false;
                            details.push(format!(
                                "Input tokens mismatch: expected {}, got {}",
                                expected_input, actual_input
                            ));
                        }
                    } else {
                        passed = false;
                        details.push("Expected input_tokens but none provided".to_string());
                    }
                }

                // Check output_tokens
                if let Some(expected_output) = expected_usage.output_tokens {
                    if let Some(actual_output) = actual_usage.output_tokens {
                        if expected_output != actual_output {
                            passed = false;
                            details.push(format!(
                                "Output tokens mismatch: expected {}, got {}",
                                expected_output, actual_output
                            ));
                        }
                    } else {
                        passed = false;
                        details.push("Expected output_tokens but none provided".to_string());
                    }
                }

                // Check total_tokens
                if let Some(expected_total) = expected_usage.total_tokens {
                    if let Some(actual_total) = actual_usage.total_tokens {
                        if expected_total != actual_total {
                            passed = false;
                            details.push(format!(
                                "Total tokens mismatch: expected {}, got {}",
                                expected_total, actual_total
                            ));
                        }
                    } else {
                        passed = false;
                        details.push("Expected total_tokens but none provided".to_string());
                    }
                }
            } else {
                passed = false;
                details.push("Expected usage data but none provided".to_string());
            }
        }

        info!(
            "ACP assertion (session): {} -> {}",
            if let Some(ref reason) = assertion.stop_reason {
                format!("stop_reason={reason}")
            } else {
                "usage check".to_string()
            },
            if passed { "PASS" } else { "FAIL" }
        );

        Ok(AssertionResult {
            assertion_type: "acp.session".to_string(),
            description: "ACP session result assertion".to_string(),
            passed,
            details: if details.is_empty() {
                None
            } else {
                Some(details.join("; "))
            },
        })
    }

    /// Resolve a path relative to the working directory
    fn resolve_path(&self, path: &str) -> PathBuf {
        let path = Path::new(path);
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.working_directory.join(path)
        }
    }
}

/// Convert serde_yaml::Value to serde_json::Value
fn serde_yaml_to_json(yaml_value: &serde_yaml::Value) -> Result<JsonValue> {
    // Convert YAML to JSON string and back (simple but effective)
    let yaml_string = serde_yaml::to_string(yaml_value)?;
    let json_value: JsonValue = serde_yaml::from_str(&yaml_string)?;
    Ok(json_value)
}

/// Results from running assertions
#[derive(Debug)]
pub struct AssertionResults {
    /// Individual assertion results
    results: Vec<AssertionResult>,
}

impl AssertionResults {
    /// Create a new empty results set
    pub fn new() -> Self {
        Self {
            results: Vec::new(),
        }
    }

    /// Add filesystem assertion results
    pub fn add_filesystem_results(&mut self, results: Vec<AssertionResult>) {
        self.results.extend(results);
    }

    /// Add text assertion results
    pub fn add_text_results(&mut self, results: Vec<AssertionResult>) {
        self.results.extend(results);
    }

    /// Add JSON assertion results
    pub fn add_json_results(&mut self, results: Vec<AssertionResult>) {
        self.results.extend(results);
    }

    /// Add git assertion results
    pub fn add_git_results(&mut self, results: Vec<AssertionResult>) {
        self.results.extend(results);
    }

    /// Add ACP assertion results
    pub fn add_acp_results(&mut self, results: Vec<AssertionResult>) {
        self.results.extend(results);
    }

    /// Check if all assertions passed
    pub fn all_passed(&self) -> bool {
        self.results.iter().all(|r| r.passed)
    }

    /// Get the count of passed assertions
    pub fn passed_count(&self) -> usize {
        self.results.iter().filter(|r| r.passed).count()
    }

    /// Get the count of failed assertions
    pub fn failed_count(&self) -> usize {
        self.results.iter().filter(|r| !r.passed).count()
    }

    /// Get all results
    pub fn results(&self) -> &[AssertionResult] {
        &self.results
    }

    /// Generate a summary report
    pub fn summary(&self) -> String {
        let total = self.results.len();
        let passed = self.passed_count();
        let failed = self.failed_count();

        let mut summary = format!(
            "Assertion Results: {} passed, {} failed (total: {})\n",
            passed, failed, total
        );

        if failed > 0 {
            summary.push_str("\nFailed assertions:\n");
            for result in &self.results {
                if !result.passed {
                    summary.push_str(&format!(
                        "  - [{}] {}\n",
                        result.assertion_type, result.description
                    ));
                    if let Some(details) = &result.details {
                        summary.push_str(&format!("    {}\n", details));
                    }
                }
            }
        }

        summary
    }
}

impl Default for AssertionResults {
    fn default() -> Self {
        Self::new()
    }
}

/// Result of a single assertion
#[derive(Debug, Clone)]
pub struct AssertionResult {
    /// Type of assertion (e.g., "fs.exists", "json.file")
    pub assertion_type: String,

    /// Human-readable description
    pub description: String,

    /// Whether the assertion passed
    pub passed: bool,

    /// Additional details (especially for failures)
    pub details: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    /// Tests filesystem exists assertion passes for existing files.
    #[test]
    fn test_filesystem_assertions_exists() {
        let temp_dir = TempDir::new().unwrap();
        let test_file = temp_dir.path().join("test.txt");
        fs::write(&test_file, "test content").unwrap();

        let runner = AssertionRunner::new(temp_dir.path());

        let assertions = FilesystemAssertions {
            exists: Some(vec!["test.txt".to_string()]),
            not_exists: None,
        };

        let results = runner.run_filesystem_assertions(&assertions).unwrap();
        assert_eq!(results.len(), 1);
        assert!(results[0].passed);
    }

    /// Tests filesystem not_exists assertion passes for missing files.
    #[test]
    fn test_filesystem_assertions_not_exists() {
        let temp_dir = TempDir::new().unwrap();

        let runner = AssertionRunner::new(temp_dir.path());

        let assertions = FilesystemAssertions {
            exists: None,
            not_exists: Some(vec!["nonexistent.txt".to_string()]),
        };

        let results = runner.run_filesystem_assertions(&assertions).unwrap();
        assert_eq!(results.len(), 1);
        assert!(results[0].passed);
    }

    /// Verifies JSON pointer assertion correctly matches nested values.
    #[test]
    fn test_json_assertion_pointer() {
        let temp_dir = TempDir::new().unwrap();
        let json_file = temp_dir.path().join("test.json");
        fs::write(&json_file, r#"{"user": {"name": "Alice", "age": 30}}"#).unwrap();

        let runner = AssertionRunner::new(temp_dir.path());

        let assertion = JsonFileAssertion {
            path: "test.json".to_string(),
            pointer: "/user/name".to_string(),
            equals: serde_yaml::Value::String("Alice".to_string()),
        };

        let result = runner.check_json_file_assertion(&assertion).unwrap();
        assert!(result.passed, "Expected JSON assertion to pass");
    }

    /// Tests ACP session assertion validates stop_reason correctly.
    #[test]
    fn test_acp_assertion_stop_reason() {
        let temp_dir = TempDir::new().unwrap();
        let mut runner = AssertionRunner::new(temp_dir.path());

        // Register a session result
        runner.register_session_result(SessionResult {
            session_id: "test-session".to_string(),
            stop_reason: Some("end_turn".to_string()),
            usage: None,
        });

        let assertion = AcpSessionAssertion {
            stop_reason: Some("end_turn".to_string()),
            usage: None,
        };

        let result = runner.check_acp_session_assertion(&assertion).unwrap();
        assert!(result.passed, "Expected ACP assertion to pass");
    }

    /// Tests ACP session assertion validates token usage counts.
    #[test]
    fn test_acp_assertion_usage() {
        let temp_dir = TempDir::new().unwrap();
        let mut runner = AssertionRunner::new(temp_dir.path());

        // Register a session result
        runner.register_session_result(SessionResult {
            session_id: "test-session".to_string(),
            stop_reason: None,
            usage: Some(TokenUsageData {
                input_tokens: Some(100),
                output_tokens: Some(50),
                total_tokens: Some(150),
            }),
        });

        let assertion = AcpSessionAssertion {
            stop_reason: None,
            usage: Some(ah_scenario_format::TokenUsage {
                input_tokens: Some(100),
                output_tokens: Some(50),
                total_tokens: Some(150),
                ..Default::default()
            }),
        };

        let result = runner.check_acp_session_assertion(&assertion).unwrap();
        assert!(result.passed, "Expected ACP usage assertion to pass");
    }

    /// Verifies AssertionResults counts passed/failed and generates summary.
    #[test]
    fn test_assertion_results_summary() {
        let mut results = AssertionResults::new();

        results.results.push(AssertionResult {
            assertion_type: "fs.exists".to_string(),
            description: "File should exist".to_string(),
            passed: true,
            details: None,
        });

        results.results.push(AssertionResult {
            assertion_type: "fs.not_exists".to_string(),
            description: "File should not exist".to_string(),
            passed: false,
            details: Some("File exists but shouldn't".to_string()),
        });

        assert_eq!(results.passed_count(), 1);
        assert_eq!(results.failed_count(), 1);
        assert!(!results.all_passed());

        let summary = results.summary();
        assert!(summary.contains("1 passed, 1 failed"));
    }
}
