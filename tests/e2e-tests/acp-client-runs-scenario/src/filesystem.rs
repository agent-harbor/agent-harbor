// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Filesystem operation handlers for test ACP client.
//!
//! Implements file read/write operations for the test harness, with support for
//! validation against scenario expectations.

use ah_scenario_format::{AgentEditsData, FileReadSpec, FileSeed, TimelineEvent};
use anyhow::{Context, Result, bail};
use serde_yaml::Value;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use tracing::{debug, info, warn};

/// Manager for file system operations in the test environment
///
/// The FilesystemManager handles both file read and write operations for the test harness:
/// - For reads: Uses scenario expectations (agentFileReads) to provide expected content
/// - For writes: Tracks written files and their content for verification
/// - Supports partial reads with line offset and limit parameters
pub struct FilesystemManager {
    /// Base directory for file operations
    base_dir: PathBuf,

    /// Initial file contents from scenario (path → expected content).
    ///
    /// Populated from repo.files and agentFileReads events in the scenario
    /// timeline. These files are written to the temporary workspace before the
    /// agent runs so real filesystem tools and test-client file reads observe
    /// the same scenario state.
    expected_files: HashMap<PathBuf, String>,

    /// Files written during test execution (path → content)
    /// Tracks all file writes for later verification
    written_files: HashMap<PathBuf, String>,
}

impl FilesystemManager {
    /// Create a new filesystem manager
    pub fn new(base_dir: impl AsRef<Path>) -> Self {
        Self {
            base_dir: base_dir.as_ref().to_path_buf(),
            expected_files: HashMap::new(),
            written_files: HashMap::new(),
        }
    }

    /// Register initial repository files from scenario repo.files.
    pub fn register_repo_files(&mut self, files: &[FileSeed]) {
        for file in files {
            let path = match self.resolve_path(Path::new(&file.path)) {
                Ok(path) => path,
                Err(e) => {
                    warn!("Failed to resolve repo file path '{}': {}", file.path, e);
                    continue;
                }
            };

            let content = yaml_value_to_string(&file.contents);
            debug!(
                "Registering repo file: {} ({} bytes)",
                path.display(),
                content.len()
            );
            self.expected_files.insert(path, content);
        }
    }

    /// Register expected file content from scenario
    ///
    /// This method processes agentFileReads events from the scenario timeline,
    /// storing the expected content for each file path. When the agent requests
    /// to read a file, the manager will return the corresponding expected content.
    pub fn register_expected_files(&mut self, timeline: &[TimelineEvent]) {
        let mut scenario_written_files = HashSet::new();

        for event in timeline {
            match event {
                TimelineEvent::AgentFileReads {
                    agent_file_reads, ..
                } => {
                    for file_spec in &agent_file_reads.files {
                        let path = match self.resolve_path(Path::new(&file_spec.path)) {
                            Ok(path) => path,
                            Err(e) => {
                                warn!(
                                    "Failed to resolve expected file path '{}': {}",
                                    file_spec.path, e
                                );
                                continue;
                            }
                        };
                        if scenario_written_files.contains(&path) {
                            debug!(
                                "Skipping materialized read fixture for scenario-written file: {}",
                                path.display()
                            );
                            continue;
                        }

                        let content = self.extract_expected_content(file_spec);
                        debug!(
                            "Registering expected file: {} ({} bytes)",
                            path.display(),
                            content.len()
                        );
                        self.expected_files.insert(path, content);
                    }
                }
                TimelineEvent::AgentToolUse { agent_tool_use, .. } => {
                    if !tool_status_is_failure(agent_tool_use.status.as_deref()) {
                        if let Some(path) = scenario_file_write_path(
                            &agent_tool_use.tool_name,
                            &agent_tool_use.args,
                        ) {
                            if let Ok(full_path) = self.resolve_path(Path::new(path)) {
                                scenario_written_files.insert(full_path);
                            }
                        }
                    }
                }
                TimelineEvent::AgentEdits { agent_edits, .. } => {
                    for path in agent_edit_paths(agent_edits) {
                        if let Ok(full_path) = self.resolve_path(Path::new(path)) {
                            scenario_written_files.insert(full_path);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    /// Write registered expected files into the test workspace.
    ///
    /// Real agents such as OpenCode execute their own file tools against the
    /// workspace instead of calling the test client's `read_text_file` method.
    /// Materializing `agentFileReads` fixtures keeps those real tool calls
    /// aligned with the scenario expectations.
    pub async fn materialize_expected_files(&self) -> Result<()> {
        for (full_path, content) in &self.expected_files {
            if full_path.strip_prefix(&self.base_dir).is_err() {
                bail!(
                    "Refusing to materialize expected file outside test workspace: {}",
                    full_path.display()
                );
            }

            if let Some(parent) = full_path.parent() {
                tokio::fs::create_dir_all(parent).await.with_context(|| {
                    format!(
                        "Failed to create parent directories for expected file: {}",
                        full_path.display()
                    )
                })?;
            }

            tokio::fs::write(full_path, content).await.with_context(|| {
                format!("Failed to write expected file: {}", full_path.display())
            })?;

            info!(
                "Materialized expected file: {} ({} bytes)",
                full_path.display(),
                content.len()
            );
        }

        Ok(())
    }

    /// Extract expected content from a file read spec
    ///
    /// The expected_content field can be either a simple string or a YAML value
    /// that needs to be converted to a string representation.
    fn extract_expected_content(&self, spec: &FileReadSpec) -> String {
        match &spec.expected_content {
            Some(value) => yaml_value_to_string(value),
            None => {
                // No expected content specified - use empty string
                warn!(
                    "No expected content for file: {}, using empty string",
                    spec.path
                );
                String::new()
            }
        }
    }

    /// Read a text file
    ///
    /// Reads file content from scenario expectations if available, otherwise
    /// attempts to read from the filesystem. Supports partial reads with line
    /// offset and limit parameters.
    ///
    /// # Parameters
    /// - `path`: File path (absolute or relative to base_dir)
    /// - `line`: Starting line number (1-based, as per ACP spec)
    /// - `limit`: Maximum number of lines to return
    ///
    /// # Notes
    /// The ACP spec uses 1-based line numbers, but we convert to 0-based internally
    /// for array indexing.
    pub async fn read_text_file(
        &self,
        path: impl AsRef<Path>,
        line: Option<u32>,
        limit: Option<u32>,
    ) -> Result<String> {
        let full_path = self.resolve_path(path.as_ref())?;
        debug!(
            "Reading file: {} (line={:?}, limit={:?})",
            full_path.display(),
            line,
            limit
        );

        // First check if we have expected content from the scenario
        let content = if let Some(expected) = self.expected_files.get(&full_path) {
            debug!("Using expected content from scenario");
            expected.clone()
        } else {
            // Fallback to reading from filesystem
            debug!("Reading from filesystem (no scenario expectation)");
            tokio::fs::read_to_string(&full_path)
                .await
                .with_context(|| format!("Failed to read file: {}", full_path.display()))?
        };

        // Apply line offset and limit if specified
        let result = self.apply_line_range(&content, line, limit);

        debug!("Returning {} bytes", result.len());
        Ok(result)
    }

    /// Apply line offset and limit to file content
    ///
    /// Implements ACP spec for partial file reads:
    /// - `line` parameter is 1-based (as per ACP spec)
    /// - `limit` specifies maximum number of lines to return
    /// - Returns lines joined with newline characters
    fn apply_line_range(&self, content: &str, line: Option<u32>, limit: Option<u32>) -> String {
        if line.is_none() && limit.is_none() {
            // No range specified - return full content
            return content.to_string();
        }

        let lines: Vec<&str> = content.lines().collect();

        // Convert 1-based line number to 0-based index
        let start = line.map(|l| (l.saturating_sub(1)) as usize).unwrap_or(0);

        // Calculate end index
        let end = if let Some(lim) = limit {
            (start + lim as usize).min(lines.len())
        } else {
            lines.len()
        };

        // Handle out-of-range start
        if start >= lines.len() {
            return String::new();
        }

        lines[start..end].join("\n")
    }

    /// Write a text file
    ///
    /// Writes file content to the filesystem and records it for later verification.
    /// Creates parent directories as needed.
    pub async fn write_text_file(&self, path: impl AsRef<Path>, content: &str) -> Result<()> {
        let full_path = self.resolve_path(path.as_ref())?;
        debug!("Writing file: {}", full_path.display());

        // Create parent directories if needed
        if let Some(parent) = full_path.parent() {
            tokio::fs::create_dir_all(parent).await.with_context(|| {
                format!(
                    "Failed to create parent directories for: {}",
                    full_path.display()
                )
            })?;
        }

        tokio::fs::write(&full_path, content)
            .await
            .with_context(|| format!("Failed to write file: {}", full_path.display()))?;

        info!("Wrote {} bytes to {}", content.len(), full_path.display());
        Ok(())
    }

    /// Record a file write (non-async version for internal tracking)
    ///
    /// This method is called to track file writes without performing the actual
    /// filesystem operation. Useful for testing and verification.
    pub fn record_write(&mut self, path: impl AsRef<Path>, content: String) {
        let full_path = match self.resolve_path(path.as_ref()) {
            Ok(p) => p,
            Err(e) => {
                warn!("Failed to resolve path for write tracking: {}", e);
                return;
            }
        };

        debug!(
            "Recording write: {} ({} bytes)",
            full_path.display(),
            content.len()
        );
        self.written_files.insert(full_path, content);
    }

    /// Get all written files for verification
    pub fn written_files(&self) -> &HashMap<PathBuf, String> {
        &self.written_files
    }

    /// Get expected content for a file (if registered from scenario)
    pub fn expected_content(&self, path: impl AsRef<Path>) -> Option<&String> {
        let full_path = self.resolve_path(path.as_ref()).ok()?;
        self.expected_files.get(&full_path)
    }

    /// Resolve a path relative to the base directory
    fn resolve_path(&self, path: &Path) -> Result<PathBuf> {
        if path.is_absolute() {
            Ok(path.to_path_buf())
        } else {
            Ok(self.base_dir.join(path))
        }
    }

    /// Get the base directory
    pub fn base_dir(&self) -> &Path {
        &self.base_dir
    }
}

fn tool_status_is_failure(status: Option<&str>) -> bool {
    matches!(
        status.unwrap_or("ok").to_ascii_lowercase().as_str(),
        "error" | "failed" | "failure"
    )
}

fn scenario_file_write_path<'a>(
    tool_name: &str,
    args: &'a HashMap<String, serde_yaml::Value>,
) -> Option<&'a str> {
    let normalized = normalize_tool_name(tool_name);
    let path_keys: &[&str] = match normalized.as_str() {
        "writefile" | "write" | "editfile" | "edit" => &["path", "file_path"],
        _ => return None,
    };

    path_keys.iter().find_map(|key| args.get(*key)?.as_str())
}

fn agent_edit_paths(agent_edits: &AgentEditsData) -> Vec<&str> {
    match agent_edits {
        AgentEditsData::Extended(edits) => {
            edits.files.iter().map(|file| file.path.as_str()).collect()
        }
        AgentEditsData::Simple(edit) => vec![edit.path.as_str()],
    }
}

fn normalize_tool_name(tool_name: &str) -> String {
    tool_name
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .map(|ch| ch.to_ascii_lowercase())
        .collect()
}

fn yaml_value_to_string(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        // For non-string values (numbers, objects, etc.), convert to YAML string.
        value => serde_yaml::to_string(value).unwrap_or_else(|_| format!("{:?}", value)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tests expected files can be materialized for real agent filesystem tools.
    #[tokio::test]
    async fn test_materialize_expected_files_writes_relative_fixtures() -> Result<()> {
        let temp_dir = tempfile::TempDir::new()?;
        let scenario: ah_scenario_format::Scenario = serde_yaml::from_str(
            r#"
name: materialize_expected_files
timeline:
  - agentFileReads:
      files:
        - path: "config.json"
          expectedContent: '{"key": "value"}'
"#,
        )?;
        let plain_events: Vec<TimelineEvent> =
            scenario.timeline.iter().map(|t| t.event.clone()).collect();
        let mut fs_mgr = FilesystemManager::new(temp_dir.path());

        fs_mgr.register_expected_files(&plain_events);

        assert_eq!(
            fs_mgr.expected_content("config.json").map(String::as_str),
            Some(r#"{"key": "value"}"#)
        );

        fs_mgr.materialize_expected_files().await?;

        let materialized = tokio::fs::read_to_string(temp_dir.path().join("config.json")).await?;
        assert_eq!(materialized, r#"{"key": "value"}"#);

        Ok(())
    }

    /// Tests repo.files are materialized as initial workspace fixtures.
    #[tokio::test]
    async fn test_materialize_repo_files_writes_nested_fixtures() -> Result<()> {
        let temp_dir = tempfile::TempDir::new()?;
        let scenario: ah_scenario_format::Scenario = serde_yaml::from_str(
            r#"
name: materialize_repo_files
repo:
  files:
    - path: "config.json"
      contents: '{"key": "value"}'
    - path: "temp/a.tmp"
      contents: "delete me"
timeline: []
"#,
        )?;
        let mut fs_mgr = FilesystemManager::new(temp_dir.path());

        let repo_files = scenario
            .repo
            .as_ref()
            .and_then(|repo| repo.files.as_deref())
            .expect("scenario should include repo.files");
        fs_mgr.register_repo_files(repo_files);
        fs_mgr.materialize_expected_files().await?;

        let config = tokio::fs::read_to_string(temp_dir.path().join("config.json")).await?;
        assert_eq!(config, r#"{"key": "value"}"#);
        let nested = tokio::fs::read_to_string(temp_dir.path().join("temp/a.tmp")).await?;
        assert_eq!(nested, "delete me");

        Ok(())
    }

    #[tokio::test]
    async fn test_materialize_expected_files_skips_files_created_by_prior_tool() -> Result<()> {
        let temp_dir = tempfile::TempDir::new()?;
        let scenario: ah_scenario_format::Scenario = serde_yaml::from_str(
            r#"
name: materialize_expected_files_does_not_mask_tool_writes
timeline:
  - userInputs:
      - relativeTime: 0
        input: "create file"
  - agentToolUse:
      toolName: writeFile
      toolCallId: write-test
      args:
        file_path: "test.txt"
        content: "Hello World"
      status: ok
  - userInputs:
      - relativeTime: 1000
        input: "read file"
  - agentFileReads:
      files:
        - path: "test.txt"
          expectedContent: "Hello World"
        - path: "seeded.txt"
          expectedContent: "Seeded"
"#,
        )?;
        let plain_events: Vec<TimelineEvent> =
            scenario.timeline.iter().map(|t| t.event.clone()).collect();
        let mut fs_mgr = FilesystemManager::new(temp_dir.path());

        fs_mgr.register_expected_files(&plain_events);
        fs_mgr.materialize_expected_files().await?;

        assert!(
            !temp_dir.path().join("test.txt").exists(),
            "read fixtures must not pre-create files the scenario writes first"
        );
        let materialized = tokio::fs::read_to_string(temp_dir.path().join("seeded.txt")).await?;
        assert_eq!(materialized, "Seeded");

        Ok(())
    }

    /// Tests apply_line_range returns full content when no range specified.
    #[test]
    fn test_apply_line_range_full_content() {
        let fs_mgr = FilesystemManager::new("/tmp");
        let content = "line1\nline2\nline3\nline4\nline5";

        // No range - return full content
        let result = fs_mgr.apply_line_range(content, None, None);
        assert_eq!(result, content);
    }

    /// Tests apply_line_range with offset skips initial lines correctly.
    #[test]
    fn test_apply_line_range_with_offset() {
        let fs_mgr = FilesystemManager::new("/tmp");
        let content = "line1\nline2\nline3\nline4\nline5";

        // Start at line 3 (1-based)
        let result = fs_mgr.apply_line_range(content, Some(3), None);
        assert_eq!(result, "line3\nline4\nline5");
    }

    /// Tests apply_line_range with limit returns correct number of lines.
    #[test]
    fn test_apply_line_range_with_limit() {
        let fs_mgr = FilesystemManager::new("/tmp");
        let content = "line1\nline2\nline3\nline4\nline5";

        // First 3 lines
        let result = fs_mgr.apply_line_range(content, None, Some(3));
        assert_eq!(result, "line1\nline2\nline3");
    }

    /// Tests apply_line_range with both offset and limit extracts middle lines.
    #[test]
    fn test_apply_line_range_with_offset_and_limit() {
        let fs_mgr = FilesystemManager::new("/tmp");
        let content = "line1\nline2\nline3\nline4\nline5";

        // Lines 2-4 (1-based: start at line 2, read 3 lines)
        let result = fs_mgr.apply_line_range(content, Some(2), Some(3));
        assert_eq!(result, "line2\nline3\nline4");
    }

    /// Tests apply_line_range handles out-of-bounds offsets gracefully.
    #[test]
    fn test_apply_line_range_out_of_bounds() {
        let fs_mgr = FilesystemManager::new("/tmp");
        let content = "line1\nline2\nline3";

        // Start beyond end
        let result = fs_mgr.apply_line_range(content, Some(10), None);
        assert_eq!(result, "");

        // Limit exceeds available lines
        let result = fs_mgr.apply_line_range(content, Some(2), Some(10));
        assert_eq!(result, "line2\nline3");
    }
}
