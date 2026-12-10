// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Evidence capture for loop driver sessions.
//!
//! This module handles capturing all artifacts and evidence from agent sessions,
//! including prompts, transcripts, diffs, and verification results.

use ah_process_output::ReliableOutput;
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use loop_driver_poc::SnapshotRecord;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

/// Evidence collector for a single agent session.
///
/// Creates a timestamped output directory and captures all session artifacts:
/// - Task prompt
/// - ACP message transcript
/// - Agent stdout/stderr
/// - Workspace changes (git diff)
/// - Exit status
/// - Verification results
/// - Review summary
/// - Filesystem snapshots (when enabled)
#[derive(Clone)]
pub struct EvidenceCollector {
    /// Output directory for this session's evidence
    output_dir: PathBuf,

    /// Workspace directory being monitored
    workspace_dir: PathBuf,

    /// ACP transcript buffer
    acp_transcript: Vec<String>,

    /// Stdout capture buffer
    stdout_buffer: Vec<String>,

    /// Stderr capture buffer
    stderr_buffer: Vec<String>,

    /// Coordinator ACP transcript buffer
    coordinator_transcript: Vec<String>,

    /// Supervisor ACP transcript buffer
    supervisor_transcript: Vec<String>,

    /// Filesystem snapshots taken during the session (for time-travel)
    snapshots: Vec<SnapshotRecord>,
}

/// Exit status information
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExitStatus {
    /// Exit code (None if killed by signal)
    pub exit_code: Option<i32>,

    /// Completion reason
    pub completion_reason: CompletionReason,

    /// Timestamp when session ended
    pub ended_at: DateTime<Utc>,
}

/// Reason for session completion
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum CompletionReason {
    /// Agent completed normally
    Normal,

    /// Session timed out
    Timeout,

    /// Agent crashed or exited with error
    Error,

    /// Manually stopped
    Stopped,
}

impl EvidenceCollector {
    /// Create a new evidence collector.
    ///
    /// This creates a timestamped output directory under:
    /// `{workspace}/../loop-driver-runs/{timestamp}_{task_slug}/`
    ///
    /// # Arguments
    ///
    /// * `workspace_dir` - The workspace directory being monitored
    /// * `task_description` - Brief description of the task (used for directory name)
    ///
    /// # Returns
    ///
    /// A new evidence collector ready to capture session artifacts.
    pub fn new(workspace_dir: &Path, task_description: &str) -> Result<Self> {
        let workspace_parent =
            workspace_dir.parent().context("Workspace must have a parent directory")?;

        let runs_dir = workspace_parent.join("loop-driver-runs");
        fs::create_dir_all(&runs_dir).context("Failed to create loop-driver-runs directory")?;

        // Create slug from task description (alphanumeric + dashes, max 50 chars)
        let task_slug: String = task_description
            .chars()
            .filter(|c| c.is_alphanumeric() || c.is_whitespace() || *c == '-')
            .collect::<String>()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join("-")
            .chars()
            .take(50)
            .collect();

        let timestamp = Utc::now().format("%Y%m%d_%H%M%S");
        let dir_name = format!("{}_{}", timestamp, task_slug);
        let output_dir = runs_dir.join(dir_name);

        fs::create_dir_all(&output_dir).context("Failed to create evidence output directory")?;

        tracing::info!(
            output_dir = %output_dir.display(),
            "Created evidence collection directory"
        );

        Ok(Self {
            output_dir,
            workspace_dir: workspace_dir.to_path_buf(),
            acp_transcript: Vec::new(),
            stdout_buffer: Vec::new(),
            stderr_buffer: Vec::new(),
            coordinator_transcript: Vec::new(),
            supervisor_transcript: Vec::new(),
            snapshots: Vec::new(),
        })
    }

    /// Get the output directory path.
    pub fn output_dir(&self) -> &Path {
        &self.output_dir
    }

    /// Write the initial task prompt.
    ///
    /// Creates `01_task_prompt.txt` with the exact prompt sent to the agent.
    pub fn write_task_prompt(&self, prompt: &str) -> Result<()> {
        let path = self.output_dir.join("01_task_prompt.txt");
        fs::write(&path, prompt).context("Failed to write task prompt")?;
        tracing::debug!("Wrote task prompt to {}", path.display());
        Ok(())
    }

    /// Write the status file before session starts.
    ///
    /// Creates `08_status_file_before.org` with the status file content.
    pub fn write_status_file_before(&self, status_file_path: &Path) -> Result<()> {
        let content = fs::read_to_string(status_file_path).with_context(|| {
            format!("Failed to read status file: {}", status_file_path.display())
        })?;
        let path = self.output_dir.join("08_status_file_before.org");
        fs::write(&path, content).context("Failed to write status file before")?;
        tracing::debug!("Wrote status file before to {}", path.display());
        Ok(())
    }

    /// Write the status file after session ends.
    ///
    /// Creates `09_status_file_after.org` with the status file content.
    pub fn write_status_file_after(&self, status_file_path: &Path) -> Result<()> {
        let content = fs::read_to_string(status_file_path).with_context(|| {
            format!("Failed to read status file: {}", status_file_path.display())
        })?;
        let path = self.output_dir.join("09_status_file_after.org");
        fs::write(&path, content).context("Failed to write status file after")?;
        tracing::debug!("Wrote status file after to {}", path.display());
        Ok(())
    }

    /// Record an ACP message in the transcript.
    ///
    /// Messages are buffered and written to `02_acp_transcript.jsonl` on finalize.
    pub fn record_acp_message(&mut self, message: &str) {
        self.acp_transcript.push(message.to_string());
    }

    /// Flush implementation evidence to disk.
    ///
    /// This writes the ACP transcript, stdout, stderr, and workspace diff to disk
    /// so they can be read by subsequent agents (e.g., the coordinator).
    /// Call this after the implementation agent completes but before running other agents.
    pub fn flush_implementation_evidence(&self) -> Result<()> {
        // Write ACP transcript
        let transcript_path = self.output_dir.join("02_acp_transcript.jsonl");
        let transcript_content = self.acp_transcript.join("\n");
        fs::write(&transcript_path, transcript_content)
            .context("Failed to write ACP transcript")?;
        tracing::debug!(
            "Flushed ACP transcript ({} messages) to {}",
            self.acp_transcript.len(),
            transcript_path.display()
        );

        // Write stdout
        let stdout_path = self.output_dir.join("03_agent_stdout.txt");
        let stdout_content = self.stdout_buffer.join("");
        fs::write(&stdout_path, stdout_content).context("Failed to write stdout")?;

        // Write stderr
        let stderr_path = self.output_dir.join("04_agent_stderr.txt");
        let stderr_content = self.stderr_buffer.join("");
        fs::write(&stderr_path, stderr_content).context("Failed to write stderr")?;

        // Capture workspace diff (if it's a git repository)
        let diff_path = self.output_dir.join("05_workspace_diff.patch");
        let diff = self.capture_workspace_diff().unwrap_or_else(|_| {
            "(Workspace is not a git repository or git diff failed)\n".to_string()
        });
        fs::write(&diff_path, diff).context("Failed to write workspace diff")?;

        Ok(())
    }

    /// Record stdout output.
    pub fn record_stdout(&mut self, output: &str) {
        self.stdout_buffer.push(output.to_string());
    }

    /// Record stderr output.
    #[allow(dead_code)]
    pub fn record_stderr(&mut self, output: &str) {
        self.stderr_buffer.push(output.to_string());
    }

    /// Record a filesystem snapshot taken during the session.
    ///
    /// Snapshots are buffered and written to `26_snapshots.jsonl` on finalize.
    /// Each snapshot represents a point-in-time state of the workspace that
    /// can be restored for time-travel debugging.
    pub fn record_snapshot(&mut self, snapshot: &SnapshotRecord) {
        tracing::debug!(
            snapshot_id = %snapshot.id,
            label = %snapshot.label,
            sequence = snapshot.sequence,
            "Recording snapshot in evidence"
        );
        self.snapshots.push(snapshot.clone());
    }

    /// Get all recorded snapshots.
    #[allow(dead_code)] // Public API for snapshot access
    pub fn get_snapshots(&self) -> &[SnapshotRecord] {
        &self.snapshots
    }

    /// Get a snapshot by ID.
    #[allow(dead_code)] // Public API for snapshot access
    pub fn get_snapshot(&self, id: &str) -> Option<&SnapshotRecord> {
        self.snapshots.iter().find(|s| s.id == id)
    }

    /// Get the last snapshot taken.
    #[allow(dead_code)] // Public API for snapshot access
    pub fn get_last_snapshot(&self) -> Option<&SnapshotRecord> {
        self.snapshots.last()
    }

    /// Write the coordinator prompt.
    ///
    /// Creates `11_coordinator_prompt.txt` with the full prompt sent to the coordinator.
    pub fn write_coordinator_prompt(&self, prompt: &str) -> Result<()> {
        let path = self.output_dir.join("11_coordinator_prompt.txt");
        fs::write(&path, prompt).context("Failed to write coordinator prompt")?;
        tracing::debug!("Wrote coordinator prompt to {}", path.display());
        Ok(())
    }

    /// Record a coordinator ACP message in the transcript.
    ///
    /// Messages are buffered and written to `12_coordinator_transcript.jsonl` on finalize.
    pub fn record_coordinator_acp_message(&mut self, message: &str) {
        self.coordinator_transcript.push(message.to_string());
    }

    /// Write the coordinator output JSON.
    ///
    /// Creates `13_coordinator_output.json` with the parsed coordinator decision.
    pub fn write_coordinator_output(
        &self,
        output: &crate::coordinator::CoordinatorOutput,
    ) -> Result<()> {
        let path = self.output_dir.join("13_coordinator_output.json");
        let json = serde_json::to_string_pretty(output)
            .context("Failed to serialize coordinator output")?;
        fs::write(&path, json).context("Failed to write coordinator output")?;
        tracing::debug!("Wrote coordinator output to {}", path.display());
        Ok(())
    }

    /// Write the reviewer prompt.
    ///
    /// Creates `14_reviewer_<n>_prompt.txt` with the full prompt sent to the reviewer.
    ///
    /// # Arguments
    ///
    /// * `reviewer_index` - Index of the reviewer (0-based)
    /// * `prompt` - The prompt text
    pub fn write_reviewer_prompt(&self, reviewer_index: usize, prompt: &str) -> Result<()> {
        let path = self.output_dir.join(format!("14_reviewer_{}_prompt.txt", reviewer_index));
        fs::write(&path, prompt).context("Failed to write reviewer prompt")?;
        tracing::debug!(
            "Wrote reviewer {} prompt to {}",
            reviewer_index,
            path.display()
        );
        Ok(())
    }

    /// Record a reviewer ACP message in the transcript.
    ///
    /// Messages are buffered in a reviewer-specific buffer and written to
    /// `15_reviewer_<n>_transcript.jsonl` on finalize.
    ///
    /// # Arguments
    ///
    /// * `reviewer_index` - Index of the reviewer (0-based)
    /// * `message` - The ACP message
    pub fn record_reviewer_acp_message(&mut self, reviewer_index: usize, message: &str) {
        // For simplicity in M3, we write immediately rather than buffering
        // This avoids needing to maintain per-reviewer buffers
        let path = self.output_dir.join(format!("15_reviewer_{}_transcript.jsonl", reviewer_index));

        // Append to file
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .unwrap_or_else(|e| {
                tracing::warn!(
                    error = %e,
                    "Failed to open reviewer transcript file for appending"
                );
                // Create a dummy file handle that will fail silently
                std::fs::File::create("/dev/null").unwrap()
            });

        use std::io::Write;
        writeln!(file, "{}", message).ok();
    }

    /// Write the reviewer output JSON.
    ///
    /// Creates `16_reviewer_<n>_output.json` with the parsed reviewer output.
    ///
    /// # Arguments
    ///
    /// * `reviewer_index` - Index of the reviewer (0-based)
    /// * `output` - The reviewer output
    pub fn write_reviewer_output(
        &self,
        reviewer_index: usize,
        output: &crate::review_runner::ReviewerOutput,
    ) -> Result<()> {
        let path = self.output_dir.join(format!("16_reviewer_{}_output.json", reviewer_index));
        let json =
            serde_json::to_string_pretty(output).context("Failed to serialize reviewer output")?;
        fs::write(&path, json).context("Failed to write reviewer output")?;
        tracing::debug!(
            "Wrote reviewer {} output to {}",
            reviewer_index,
            path.display()
        );
        Ok(())
    }

    /// Write the reviewer workspace diff.
    ///
    /// Creates `17_reviewer_<n>_workspace_diff.patch` with the workspace changes
    /// after the reviewer completed.
    ///
    /// # Arguments
    ///
    /// * `reviewer_index` - Index of the reviewer (0-based)
    /// * `diff` - The diff content
    pub fn write_reviewer_diff(&self, reviewer_index: usize, diff: &str) -> Result<()> {
        let path = self.output_dir.join(format!(
            "17_reviewer_{}_workspace_diff.patch",
            reviewer_index
        ));
        fs::write(&path, diff).context("Failed to write reviewer diff")?;
        tracing::debug!(
            "Wrote reviewer {} diff to {}",
            reviewer_index,
            path.display()
        );
        Ok(())
    }

    /// Write the supervisor prompt.
    ///
    /// Creates `18_supervisor_prompt.txt` with the full prompt sent to the supervisor.
    pub fn write_supervisor_prompt(&self, prompt: &str) -> Result<()> {
        let path = self.output_dir.join("18_supervisor_prompt.txt");
        fs::write(&path, prompt).context("Failed to write supervisor prompt")?;
        tracing::debug!("Wrote supervisor prompt to {}", path.display());
        Ok(())
    }

    /// Write the supervisor test results.
    ///
    /// Creates `19_supervisor_test_results.txt` with the test suite output.
    pub fn write_supervisor_test_results(
        &self,
        test_results: &crate::supervisor::TestResults,
    ) -> Result<()> {
        let path = self.output_dir.join("19_supervisor_test_results.txt");
        let content = format!(
            "Tests Passed: {}\n\nFailed Tests:\n{}\n\nFull Output:\n{}\n",
            test_results.passed,
            test_results
                .failed_tests
                .iter()
                .map(|t| format!("- {}", t))
                .collect::<Vec<_>>()
                .join("\n"),
            test_results.output
        );
        fs::write(&path, content).context("Failed to write supervisor test results")?;
        tracing::debug!("Wrote supervisor test results to {}", path.display());
        Ok(())
    }

    /// Record a supervisor ACP message in the transcript.
    ///
    /// Messages are buffered and written to `20_supervisor_transcript.jsonl` on finalize.
    pub fn record_supervisor_acp_message(&mut self, message: &str) {
        self.supervisor_transcript.push(message.to_string());
    }

    /// Write the supervisor output JSON.
    ///
    /// Creates `21_supervisor_output.json` with the supervisor's decision.
    pub fn write_supervisor_output(
        &self,
        output: &crate::supervisor::SupervisorOutput,
    ) -> Result<()> {
        let path = self.output_dir.join("21_supervisor_output.json");
        let json = serde_json::to_string_pretty(output)
            .context("Failed to serialize supervisor output")?;
        fs::write(&path, json).context("Failed to write supervisor output")?;
        tracing::debug!("Wrote supervisor output to {}", path.display());
        Ok(())
    }

    /// Finalize evidence collection and write all artifacts.
    ///
    /// This writes:
    /// - `02_acp_transcript.jsonl` - All ACP messages
    /// - `03_agent_stdout.txt` - Captured stdout
    /// - `04_agent_stderr.txt` - Captured stderr
    /// - `05_workspace_diff.patch` - Git diff of workspace changes
    /// - `06_exit_status.json` - Exit code and completion reason
    /// - `07_auto_verification.json` - Verification results (if provided)
    /// - `REVIEW_THIS.md` - Summary and checklist
    pub fn finalize(
        &self,
        exit_status: &ExitStatus,
        verification_results: Option<&super::verification::VerificationResults>,
    ) -> Result<()> {
        // Write ACP transcript
        let transcript_path = self.output_dir.join("02_acp_transcript.jsonl");
        let transcript_content = self.acp_transcript.join("\n");
        fs::write(&transcript_path, transcript_content)
            .context("Failed to write ACP transcript")?;

        // Write stdout
        let stdout_path = self.output_dir.join("03_agent_stdout.txt");
        let stdout_content = self.stdout_buffer.join("");
        fs::write(&stdout_path, stdout_content).context("Failed to write stdout")?;

        // Write stderr
        let stderr_path = self.output_dir.join("04_agent_stderr.txt");
        let stderr_content = self.stderr_buffer.join("");
        fs::write(&stderr_path, stderr_content).context("Failed to write stderr")?;

        // Capture workspace diff (if it's a git repository)
        let diff_path = self.output_dir.join("05_workspace_diff.patch");
        let diff = self.capture_workspace_diff().unwrap_or_else(|_| {
            "(Workspace is not a git repository or git diff failed)\n".to_string()
        });
        fs::write(&diff_path, diff).context("Failed to write workspace diff")?;

        // Capture status file diff (if before and after exist)
        self.capture_status_file_diff().unwrap_or_else(|e| {
            tracing::debug!("Could not capture status file diff: {}", e);
        });

        // Write coordinator transcript if present
        if !self.coordinator_transcript.is_empty() {
            let coordinator_transcript_path =
                self.output_dir.join("12_coordinator_transcript.jsonl");
            let transcript_content = self.coordinator_transcript.join("\n");
            fs::write(&coordinator_transcript_path, transcript_content)
                .context("Failed to write coordinator transcript")?;
        }

        // Write supervisor transcript if present
        if !self.supervisor_transcript.is_empty() {
            let supervisor_transcript_path = self.output_dir.join("20_supervisor_transcript.jsonl");
            let transcript_content = self.supervisor_transcript.join("\n");
            fs::write(&supervisor_transcript_path, transcript_content)
                .context("Failed to write supervisor transcript")?;
        }

        // Write exit status
        let exit_status_path = self.output_dir.join("06_exit_status.json");
        let exit_status_json =
            serde_json::to_string_pretty(exit_status).context("Failed to serialize exit status")?;
        fs::write(&exit_status_path, exit_status_json).context("Failed to write exit status")?;

        // Write verification results if provided
        if let Some(results) = verification_results {
            let verification_path = self.output_dir.join("07_auto_verification.json");
            let verification_json = serde_json::to_string_pretty(results)
                .context("Failed to serialize verification results")?;
            fs::write(&verification_path, verification_json)
                .context("Failed to write verification results")?;
        }

        // Write snapshots if any were recorded
        if !self.snapshots.is_empty() {
            let snapshots_path = self.output_dir.join("26_snapshots.jsonl");
            let mut snapshots_content = String::new();
            for snapshot in &self.snapshots {
                let json =
                    serde_json::to_string(snapshot).context("Failed to serialize snapshot")?;
                snapshots_content.push_str(&json);
                snapshots_content.push('\n');
            }
            fs::write(&snapshots_path, snapshots_content).context("Failed to write snapshots")?;

            tracing::info!(
                count = self.snapshots.len(),
                path = %snapshots_path.display(),
                "Wrote snapshot records"
            );
        }

        // Generate review summary
        self.generate_review_summary(exit_status, verification_results)?;

        tracing::info!(
            output_dir = %self.output_dir.display(),
            "Finalized evidence collection"
        );

        Ok(())
    }

    /// Capture git diff of workspace changes.
    fn capture_workspace_diff(&self) -> Result<String> {
        use std::process::Command;

        let output = Command::new("git")
            .arg("diff")
            .arg("HEAD")
            .current_dir(&self.workspace_dir)
            .reliable_output()
            .context("Failed to run git diff")?;

        if output.status.success() {
            Ok(String::from_utf8_lossy(&output.stdout).to_string())
        } else {
            anyhow::bail!(
                "git diff failed: {}",
                String::from_utf8_lossy(&output.stderr)
            )
        }
    }

    /// Capture diff between status file before and after.
    fn capture_status_file_diff(&self) -> Result<()> {
        let before_path = self.output_dir.join("08_status_file_before.org");
        let after_path = self.output_dir.join("09_status_file_after.org");

        // Only create diff if both files exist
        if !before_path.exists() || !after_path.exists() {
            return Ok(());
        }

        use std::process::Command;

        let output = Command::new("diff")
            .arg("-u")
            .arg(&before_path)
            .arg(&after_path)
            .reliable_output()
            .context("Failed to run diff")?;

        // diff returns non-zero when files differ, which is expected
        let diff_content = String::from_utf8_lossy(&output.stdout).to_string();

        let diff_path = self.output_dir.join("10_status_file_diff.patch");
        fs::write(&diff_path, diff_content).context("Failed to write status file diff")?;

        tracing::debug!("Wrote status file diff to {}", diff_path.display());
        Ok(())
    }

    /// Generate review summary markdown.
    fn generate_review_summary(
        &self,
        exit_status: &ExitStatus,
        verification_results: Option<&super::verification::VerificationResults>,
    ) -> Result<()> {
        let mut summary = String::new();

        summary.push_str("# Loop Driver Session Review\n\n");
        summary.push_str(&format!(
            "**Session ended:** {}\n\n",
            exit_status.ended_at.format("%Y-%m-%d %H:%M:%S UTC")
        ));
        summary.push_str(&format!(
            "**Completion reason:** {:?}\n\n",
            exit_status.completion_reason
        ));
        summary.push_str(&format!("**Exit code:** {:?}\n\n", exit_status.exit_code));

        summary.push_str("## Evidence Files\n\n");
        summary.push_str("- `01_task_prompt.txt` - The exact prompt sent to the agent\n");
        summary.push_str("- `02_acp_transcript.jsonl` - All ACP protocol messages\n");
        summary.push_str("- `03_agent_stdout.txt` - Agent standard output\n");
        summary.push_str("- `04_agent_stderr.txt` - Agent standard error\n");
        summary.push_str("- `05_workspace_diff.patch` - Git diff of workspace changes\n");
        summary.push_str("- `06_exit_status.json` - Exit status details\n");

        if verification_results.is_some() {
            summary.push_str("- `07_auto_verification.json` - Automated verification results\n");
        }

        // Status file artifacts (if present)
        if self.output_dir.join("08_status_file_before.org").exists() {
            summary.push_str("- `08_status_file_before.org` - Status file before session\n");
        }
        if self.output_dir.join("09_status_file_after.org").exists() {
            summary.push_str("- `09_status_file_after.org` - Status file after session\n");
        }
        if self.output_dir.join("10_status_file_diff.patch").exists() {
            summary.push_str("- `10_status_file_diff.patch` - Status file changes\n");
        }
        if self.output_dir.join("11_coordinator_prompt.txt").exists() {
            summary.push_str("- `11_coordinator_prompt.txt` - Coordinator agent prompt\n");
        }
        if self.output_dir.join("12_coordinator_transcript.jsonl").exists() {
            summary.push_str("- `12_coordinator_transcript.jsonl` - Coordinator ACP messages\n");
        }
        if self.output_dir.join("13_coordinator_output.json").exists() {
            summary.push_str("- `13_coordinator_output.json` - Coordinator decision output\n");
        }

        // Reviewer artifacts (numbered 14-17 for each reviewer)
        let mut reviewer_index = 0;
        while self
            .output_dir
            .join(format!("14_reviewer_{}_prompt.txt", reviewer_index))
            .exists()
        {
            summary.push_str(&format!(
                "- `14_reviewer_{}_prompt.txt` - Reviewer {} prompt\n",
                reviewer_index, reviewer_index
            ));
            if self
                .output_dir
                .join(format!("15_reviewer_{}_transcript.jsonl", reviewer_index))
                .exists()
            {
                summary.push_str(&format!(
                    "- `15_reviewer_{}_transcript.jsonl` - Reviewer {} ACP messages\n",
                    reviewer_index, reviewer_index
                ));
            }
            if self
                .output_dir
                .join(format!("16_reviewer_{}_output.json", reviewer_index))
                .exists()
            {
                summary.push_str(&format!(
                    "- `16_reviewer_{}_output.json` - Reviewer {} output\n",
                    reviewer_index, reviewer_index
                ));
            }
            if self
                .output_dir
                .join(format!(
                    "17_reviewer_{}_workspace_diff.patch",
                    reviewer_index
                ))
                .exists()
            {
                summary.push_str(&format!(
                    "- `17_reviewer_{}_workspace_diff.patch` - Reviewer {} workspace changes\n",
                    reviewer_index, reviewer_index
                ));
            }
            reviewer_index += 1;
        }

        // Supervisor artifacts (numbered 18-21)
        if self.output_dir.join("18_supervisor_prompt.txt").exists() {
            summary.push_str("- `18_supervisor_prompt.txt` - Supervisor agent prompt\n");
        }
        if self.output_dir.join("19_supervisor_test_results.txt").exists() {
            summary.push_str("- `19_supervisor_test_results.txt` - Test suite output\n");
        }
        if self.output_dir.join("20_supervisor_transcript.jsonl").exists() {
            summary.push_str("- `20_supervisor_transcript.jsonl` - Supervisor ACP messages\n");
        }
        if self.output_dir.join("21_supervisor_output.json").exists() {
            summary.push_str("- `21_supervisor_output.json` - Supervisor decision\n");
        }

        // Parallel review artifacts (M6, numbered 22-25)
        if self.output_dir.join("22_parallel_snapshot.json").exists() {
            summary.push_str("- `22_parallel_snapshot.json` - Base snapshot metadata\n");
        }
        if self.output_dir.join("23_parallel_branches.json").exists() {
            summary.push_str("- `23_parallel_branches.json` - Branch creation details\n");
        }
        if self.output_dir.join("24_parallel_timeline.json").exists() {
            summary.push_str("- `24_parallel_timeline.json` - Execution timeline\n");
        }
        if self.output_dir.join("25_merge_result.json").exists() {
            summary.push_str("- `25_merge_result.json` - Merge outcome\n");
        }

        // Filesystem snapshots for time-travel (M3, numbered 26)
        if !self.snapshots.is_empty() {
            summary.push_str(&format!(
                "- `26_snapshots.jsonl` - {} filesystem snapshots for time-travel\n",
                self.snapshots.len()
            ));
        }

        summary.push_str("\n## Review Checklist\n\n");

        if let Some(results) = verification_results {
            if results.tests_run {
                summary.push_str(&format!(
                    "- [{}] Tests passed\n",
                    if results.tests_passed { "x" } else { " " }
                ));
            } else {
                summary.push_str(
                    "- [ ] Tests passed (not run: no test command in AGENTS.md at the start)\n",
                );
            }
            summary.push_str(&format!(
                "- [{}] Expected files exist\n",
                if results.expected_files_exist {
                    "x"
                } else {
                    " "
                }
            ));
            summary.push_str(&format!(
                "- [{}] Status file valid\n",
                if results.status_file_valid { "x" } else { " " }
            ));
        } else {
            summary.push_str("- [ ] Tests passed (no verification run)\n");
            summary.push_str("- [ ] Expected files exist (no verification run)\n");
            summary.push_str("- [ ] Status file valid (no verification run)\n");
        }

        summary.push_str("- [ ] Code quality acceptable\n");
        summary.push_str("- [ ] Changes match intent\n");
        summary.push_str("- [ ] No security issues\n");
        summary.push_str("- [ ] Documentation updated\n");

        summary.push_str("\n## Next Steps\n\n");
        summary.push_str("1. Review the workspace diff to understand what changed\n");
        summary.push_str("2. Check the ACP transcript for agent reasoning\n");
        summary.push_str("3. Verify tests and verification results\n");
        summary.push_str("4. Decide whether to accept, reject, or iterate\n");

        let review_path = self.output_dir.join("REVIEW_THIS.md");
        fs::write(&review_path, summary).context("Failed to write review summary")?;

        Ok(())
    }
}
