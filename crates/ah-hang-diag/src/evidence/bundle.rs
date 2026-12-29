// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Evidence bundle for hang diagnosis results.
//!
//! This module defines the `HangEvidenceBundle` struct which represents
//! a complete diagnosis result that can be stored, transmitted, or
//! presented to an LLM for analysis. The bundle is designed to be
//! self-contained and includes all relevant context about a hang
//! diagnosis, including classification, evidence, and remediation actions.
//!
//! # Security
//!
//! Evidence bundles may contain sensitive information such as command output
//! or process details. Use the `redact_evidence_bundle` function from the
//! `redaction` module to remove sensitive data before transmitting bundles
//! to external systems.

use crate::network::NetworkDiagnostics;
use crate::runtime::RuntimeDiagnostic;
use crate::{BlockedCategory, Classification};
use ah_proc_inspect::{FdInfo, ProcessInfo};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::super::remediation::RemediationAction;

/// Diagnostic levels representing the depth of analysis performed.
///
/// Higher levels require more time but provide more detailed information.
/// See the `budget` module for time budgets associated with each level.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum DiagnosticLevel {
    /// Quick classification (200ms budget).
    ///
    /// Uses readily available information: process state, syscall, FD types.
    #[default]
    L0,

    /// Detailed classification (1s budget).
    ///
    /// Includes pattern matching on output and deeper FD inspection.
    L1,

    /// Stack sampling (3s budget).
    ///
    /// Includes stack traces for deadlock detection and CPU profiling.
    L2,

    /// Network diagnosis (10s budget).
    ///
    /// Includes network-specific diagnosis and timeout detection.
    L3,
}

impl DiagnosticLevel {
    /// Returns the numeric level (0-3).
    pub fn as_u8(&self) -> u8 {
        match self {
            DiagnosticLevel::L0 => 0,
            DiagnosticLevel::L1 => 1,
            DiagnosticLevel::L2 => 2,
            DiagnosticLevel::L3 => 3,
        }
    }

    /// Creates a `DiagnosticLevel` from a numeric value.
    ///
    /// Values greater than 3 are clamped to L3.
    pub fn from_u8(level: u8) -> Self {
        match level {
            0 => DiagnosticLevel::L0,
            1 => DiagnosticLevel::L1,
            2 => DiagnosticLevel::L2,
            _ => DiagnosticLevel::L3,
        }
    }
}

impl std::fmt::Display for DiagnosticLevel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DiagnosticLevel::L0 => write!(f, "L0 (quick)"),
            DiagnosticLevel::L1 => write!(f, "L1 (detailed)"),
            DiagnosticLevel::L2 => write!(f, "L2 (stack sampling)"),
            DiagnosticLevel::L3 => write!(f, "L3 (network diagnosis)"),
        }
    }
}

/// A sample of process output, capturing the beginning and end.
///
/// This is useful for providing context about what the process was doing
/// when it became blocked, without requiring the full output log.
///
/// # Truncation
///
/// If the output exceeds the configured limits, the middle portion is
/// omitted and the `truncated` flag is set. The `head` and `tail` fields
/// contain the first and last lines respectively.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OutputSample {
    /// First N lines of output.
    ///
    /// These lines provide context about how the process started and
    /// what it was working on.
    pub head: Vec<String>,

    /// Last N lines of output.
    ///
    /// These lines are most relevant for understanding the immediate
    /// context of the hang, including any prompts or error messages.
    pub tail: Vec<String>,

    /// Total number of lines in the original output.
    pub total_lines: usize,

    /// Total byte count of the original output.
    pub total_bytes: usize,

    /// Whether the output was truncated.
    ///
    /// If `true`, some lines between `head` and `tail` were omitted.
    pub truncated: bool,
}

impl OutputSample {
    /// Creates a new output sample with the given head and tail lines.
    ///
    /// The `truncated` flag is set based on whether total_lines exceeds
    /// the combined length of head and tail.
    pub fn new(
        head: Vec<String>,
        tail: Vec<String>,
        total_lines: usize,
        total_bytes: usize,
    ) -> Self {
        let truncated = total_lines > head.len() + tail.len();
        Self {
            head,
            tail,
            total_lines,
            total_bytes,
            truncated,
        }
    }

    /// Creates an output sample from a complete output string.
    ///
    /// # Arguments
    ///
    /// * `output` - The complete output string.
    /// * `head_lines` - Maximum number of lines to include in the head.
    /// * `tail_lines` - Maximum number of lines to include in the tail.
    pub fn from_output(output: &str, head_lines: usize, tail_lines: usize) -> Self {
        let total_bytes = output.len();
        let lines: Vec<&str> = output.lines().collect();
        let total_lines = lines.len();

        if total_lines <= head_lines + tail_lines {
            // No truncation needed - include all lines in head
            Self {
                head: lines.into_iter().map(String::from).collect(),
                tail: Vec::new(),
                total_lines,
                total_bytes,
                truncated: false,
            }
        } else {
            // Need to truncate - take head and tail portions
            let head: Vec<String> = lines[..head_lines].iter().map(|s| String::from(*s)).collect();
            let tail: Vec<String> =
                lines[total_lines - tail_lines..].iter().map(|s| String::from(*s)).collect();

            Self {
                head,
                tail,
                total_lines,
                total_bytes,
                truncated: true,
            }
        }
    }

    /// Creates an empty output sample (no output available).
    pub fn empty() -> Self {
        Self {
            head: Vec::new(),
            tail: Vec::new(),
            total_lines: 0,
            total_bytes: 0,
            truncated: false,
        }
    }

    /// Returns `true` if this sample contains no output.
    pub fn is_empty(&self) -> bool {
        self.total_lines == 0
    }

    /// Returns all lines in the sample, combining head and tail.
    ///
    /// If the output was truncated, a placeholder line is inserted between
    /// head and tail indicating the number of omitted lines.
    pub fn all_lines(&self) -> Vec<String> {
        let mut result = self.head.clone();
        if self.truncated {
            let omitted = self.total_lines.saturating_sub(self.head.len() + self.tail.len());
            result.push(format!("[... {} lines omitted ...]", omitted));
        }
        result.extend(self.tail.clone());
        result
    }
}

impl Default for OutputSample {
    fn default() -> Self {
        Self::empty()
    }
}

/// What one level of the diagnostic escalation ladder did.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LevelRecord {
    /// The level.
    pub level: DiagnosticLevel,
    /// What happened: `completed`, `skipped: <why>`, `failed: <why>`.
    pub outcome: String,
    /// The category the level concluded, when it ran.
    pub category: Option<BlockedCategory>,
    /// Its confidence, when it ran.
    pub confidence: Option<f32>,
    /// Wall-clock time the level took, in milliseconds.
    pub elapsed_ms: u64,
    /// The budget the level was given, in milliseconds.
    pub budget_ms: u64,
}

/// One thread's sampled stacks (L2), summarised.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThreadStackSummary {
    /// The thread.
    pub thread_id: u64,
    /// Samples taken of it.
    pub samples: u32,
    /// Share of samples in its most frequent stack (0.0–1.0).
    pub dominant_share: f32,
    /// Average pairwise similarity of its sampled stacks (0.0–1.0).
    pub similarity: f32,
    /// The most frequent stack, innermost frame first (`module!symbol`),
    /// truncated to a handful of frames.
    pub top_frames: Vec<String>,
}

/// The stack sampling evidence (L2).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StackEvidence {
    /// Where the stacks came from (`sample(1)`, `/proc/<pid>/task/*/stack`).
    pub source: String,
    /// The process that was sampled.
    pub pid: u32,
    /// Per-thread summaries.
    pub threads: Vec<ThreadStackSummary>,
}

/// The EWMA progress assessment the engine made over the diagnosis window.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProgressEvidence {
    /// Progress samples taken (whole process tree, aggregated).
    pub samples: usize,
    /// The forward-progress score (0.0–1.0).
    pub score: f64,
    /// The timeout decision the score supports (`continue`,
    /// `extend deadline due to progress`, `trigger diagnostic
    /// investigation`, `kill process immediately`).
    pub decision: String,
    /// CPU time consumed by the tree over the window, in milliseconds.
    pub cpu_time_ms: u64,
    /// System calls made over the window, when the platform counts them.
    pub syscalls: Option<u64>,
    /// File-system I/O over the window, in bytes.
    pub io_bytes: u64,
    /// Output bytes the command printed over the window, as far as they were
    /// reported: see [`Self::output_unknown`].
    pub output_bytes: u64,
    /// Whether the command's output was unknown during the window: a process
    /// of its tree stopped reporting while it went on (`ReportsEnd`), so
    /// [`Self::output_bytes`] is not what it printed and the output signal
    /// left the score (`specs/Agent-Anti-Halting.md`, "Output unknown").
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub output_unknown: bool,
    /// How long the window was, in milliseconds.
    pub window_ms: u64,
}

impl ProgressEvidence {
    /// The output part of a description: "N bytes of output", or "output
    /// unknown" when [`Self::output_unknown`], never a count that would read
    /// as the command printing nothing.
    pub fn describe_output(&self) -> String {
        if self.output_unknown {
            "output unknown".to_string()
        } else {
            format!("{} bytes of output", self.output_bytes)
        }
    }
}

/// A complete evidence bundle for a hang diagnosis.
///
/// This structure represents all the information gathered during a hang
/// diagnosis operation. It is designed to be:
///
/// - **Self-contained**: All relevant context is included.
/// - **Serializable**: Can be stored as JSON for later analysis.
/// - **LLM-friendly**: Structured for presentation to AI systems.
/// - **Redactable**: Sensitive information can be removed.
///
/// # Stability
///
/// The serialization format of this struct is considered stable and
/// should maintain backwards compatibility across versions.
///
/// # Example
///
/// ```ignore
/// use ah_hang_diag::evidence::{HangEvidenceBundle, OutputSample, DiagnosticLevel};
/// use ah_hang_diag::{Classification, BlockedCategory};
///
/// let bundle = HangEvidenceBundle::new(
///     1234,
///     Classification::new(BlockedCategory::Interactive, 0.95),
/// )
/// .with_command("npm install")
/// .with_output(OutputSample::from_output("Installing packages...\n[y/n]?", 10, 10))
/// .with_diagnostic_level(DiagnosticLevel::L1);
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HangEvidenceBundle {
    /// Unique identifier for this diagnosis.
    ///
    /// This is a UUID v4 string that uniquely identifies this diagnosis
    /// instance. It can be used to correlate logs, artifacts, and
    /// follow-up actions.
    pub diagnosis_id: String,

    /// When the diagnosis was performed.
    ///
    /// This is the wall-clock time when the diagnosis completed,
    /// which may differ slightly from when the hang was first detected.
    pub timestamp: DateTime<Utc>,

    /// The process ID that was diagnosed.
    ///
    /// This is the PID of the main process that was blocked.
    pub pid: u32,

    /// The classification result.
    ///
    /// This contains the category, confidence level, evidence strings,
    /// and per-thread blocking information.
    pub classification: Classification,

    /// The command that was running, if known.
    ///
    /// This is the command line that was used to start the process.
    /// It may be `None` if the command could not be determined.
    pub command: Option<String>,

    /// Recent output from the process (head and tail).
    ///
    /// This provides context about what the process was doing when
    /// it became blocked. The output is sampled to avoid excessive
    /// data transfer.
    pub output_sample: Option<OutputSample>,

    /// Recommended actions for the agent to take.
    ///
    /// These are generated based on the classification and provide
    /// concrete suggestions for how to resolve the hang.
    pub recommended_actions: Vec<RemediationAction>,

    /// The diagnostic level that was achieved.
    ///
    /// This indicates how deep the diagnosis went. Higher levels
    /// provide more detailed information but take longer.
    pub diagnostic_level: DiagnosticLevel,

    /// Whether any evidence was degraded.
    ///
    /// Evidence can be degraded due to:
    /// - Insufficient permissions to read process information
    /// - Timing issues (process changed state during diagnosis)
    /// - Resource constraints (not enough time for full analysis)
    ///
    /// When `true`, check `degradation_reasons` for details.
    pub degraded: bool,

    /// Reasons for evidence degradation, if `degraded` is true.
    ///
    /// Each string describes a specific issue that prevented
    /// full diagnosis.
    pub degradation_reasons: Vec<String>,

    /// The platform the diagnosis ran on (`linux`, `macos`, ...).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,

    /// The process of the tree the classification is about, when the
    /// diagnosis looked past the command's own pid (a shell waiting on a
    /// child is not where a hang is).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus_pid: Option<u32>,

    /// The command's process tree, root first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub process_tree: Vec<ProcessInfo>,

    /// The focus process's open descriptors.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub descriptors: Vec<FdInfo>,

    /// Socket diagnostics (L3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network: Option<NetworkDiagnostics>,

    /// Stack sampling evidence (L2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stacks: Option<StackEvidence>,

    /// Runtime-native diagnostics (JVM thread dumps, Node.js reports).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub runtime_diagnostics: Vec<RuntimeDiagnostic>,

    /// The progress assessment made over the diagnosis window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<ProgressEvidence>,

    /// What each level of the ladder did.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub levels: Vec<LevelRecord>,
}

impl HangEvidenceBundle {
    /// Creates a new evidence bundle with the given PID and classification.
    ///
    /// The diagnosis ID is automatically generated as a UUID v4.
    /// The timestamp is set to the current UTC time.
    pub fn new(pid: u32, classification: Classification) -> Self {
        Self {
            diagnosis_id: uuid::Uuid::new_v4().to_string(),
            timestamp: Utc::now(),
            pid,
            classification,
            command: None,
            output_sample: None,
            recommended_actions: Vec::new(),
            diagnostic_level: DiagnosticLevel::L0,
            degraded: false,
            degradation_reasons: Vec::new(),
            platform: None,
            focus_pid: None,
            process_tree: Vec::new(),
            descriptors: Vec::new(),
            network: None,
            stacks: None,
            runtime_diagnostics: Vec::new(),
            progress: None,
            levels: Vec::new(),
        }
    }

    /// Sets the command and returns self for builder-style construction.
    pub fn with_command(mut self, command: impl Into<String>) -> Self {
        self.command = Some(command.into());
        self
    }

    /// Sets the output sample and returns self for builder-style construction.
    pub fn with_output(mut self, output: OutputSample) -> Self {
        self.output_sample = Some(output);
        self
    }

    /// Adds a recommended action and returns self for builder-style construction.
    pub fn with_action(mut self, action: RemediationAction) -> Self {
        self.recommended_actions.push(action);
        self
    }

    /// Sets the recommended actions and returns self for builder-style construction.
    pub fn with_actions(mut self, actions: Vec<RemediationAction>) -> Self {
        self.recommended_actions = actions;
        self
    }

    /// Sets the diagnostic level and returns self for builder-style construction.
    pub fn with_diagnostic_level(mut self, level: DiagnosticLevel) -> Self {
        self.diagnostic_level = level;
        self
    }

    /// Marks the evidence as degraded with the given reason.
    pub fn with_degradation(mut self, reason: impl Into<String>) -> Self {
        self.degraded = true;
        self.degradation_reasons.push(reason.into());
        self
    }

    /// Returns the blocked category from the classification.
    pub fn category(&self) -> BlockedCategory {
        self.classification.category
    }

    /// Returns whether the classification requires intervention.
    pub fn requires_intervention(&self) -> bool {
        self.classification.requires_intervention()
    }

    /// Returns a one-line summary of the diagnosis.
    pub fn summary(&self) -> String {
        let status = if self.degraded { " [degraded]" } else { "" };
        format!(
            "PID {} - {} - {}{}",
            self.pid,
            self.classification.category.description(),
            self.diagnostic_level,
            status
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_bundle_creation() {
        let classification = Classification::new(BlockedCategory::Interactive, 0.95);
        let bundle = HangEvidenceBundle::new(1234, classification);

        assert_eq!(bundle.pid, 1234);
        assert!(!bundle.diagnosis_id.is_empty());
        assert_eq!(bundle.diagnostic_level, DiagnosticLevel::L0);
        assert!(!bundle.degraded);
    }

    #[test]
    fn test_bundle_builder() {
        let classification = Classification::new(BlockedCategory::Interactive, 0.95);
        let bundle = HangEvidenceBundle::new(1234, classification)
            .with_command("npm install")
            .with_output(OutputSample::from_output("test output", 10, 10))
            .with_diagnostic_level(DiagnosticLevel::L1)
            .with_degradation("Permission denied for /proc/1234/fd");

        assert_eq!(bundle.command, Some("npm install".to_string()));
        assert!(bundle.output_sample.is_some());
        assert_eq!(bundle.diagnostic_level, DiagnosticLevel::L1);
        assert!(bundle.degraded);
        assert_eq!(bundle.degradation_reasons.len(), 1);
    }

    #[test]
    fn test_bundle_serialization() {
        let classification = Classification::new(BlockedCategory::Network, 0.85)
            .with_evidence("Socket blocked on recv()");
        let bundle = HangEvidenceBundle::new(5678, classification)
            .with_command("curl https://example.com")
            .with_diagnostic_level(DiagnosticLevel::L3);

        let json = serde_json::to_string(&bundle);
        assert!(json.is_ok(), "Failed to serialize bundle: {:?}", json.err());

        let json_str = match json {
            Ok(s) => s,
            Err(e) => panic!("Serialization failed: {}", e),
        };

        // Verify deserialization
        let restored: Result<HangEvidenceBundle, _> = serde_json::from_str(&json_str);
        assert!(
            restored.is_ok(),
            "Failed to deserialize bundle: {:?}",
            restored.err()
        );

        if let Ok(restored) = restored {
            assert_eq!(restored.pid, bundle.pid);
            assert_eq!(restored.diagnosis_id, bundle.diagnosis_id);
            assert_eq!(restored.command, bundle.command);
            assert_eq!(restored.diagnostic_level, bundle.diagnostic_level);
        }
    }

    #[test]
    fn test_output_sample_creation() {
        let sample = OutputSample::new(
            vec!["line 1".to_string(), "line 2".to_string()],
            vec!["line 99".to_string(), "line 100".to_string()],
            100,
            1000,
        );

        assert_eq!(sample.head.len(), 2);
        assert_eq!(sample.tail.len(), 2);
        assert_eq!(sample.total_lines, 100);
        assert_eq!(sample.total_bytes, 1000);
        assert!(sample.truncated);
    }

    #[test]
    fn test_output_sample_from_output_short() {
        let output = "line 1\nline 2\nline 3";
        let sample = OutputSample::from_output(output, 10, 10);

        // Short output should not be truncated
        assert!(!sample.truncated);
        assert_eq!(sample.total_lines, 3);
        assert_eq!(sample.head.len(), 3);
        assert!(sample.tail.is_empty());
    }

    #[test]
    fn test_output_sample_from_output_long() {
        let lines: Vec<String> = (1..=100).map(|i| format!("line {}", i)).collect();
        let output = lines.join("\n");
        let sample = OutputSample::from_output(&output, 5, 5);

        assert!(sample.truncated);
        assert_eq!(sample.total_lines, 100);
        assert_eq!(sample.head.len(), 5);
        assert_eq!(sample.tail.len(), 5);
        assert_eq!(sample.head[0], "line 1");
        assert_eq!(sample.tail[4], "line 100");
    }

    #[test]
    fn test_output_sample_all_lines() {
        let sample = OutputSample::new(
            vec!["head 1".to_string(), "head 2".to_string()],
            vec!["tail 1".to_string(), "tail 2".to_string()],
            100,
            500,
        );

        let all = sample.all_lines();
        assert_eq!(all.len(), 5); // 2 head + 1 omitted marker + 2 tail
        assert_eq!(all[0], "head 1");
        assert!(all[2].contains("96 lines omitted"));
        assert_eq!(all[4], "tail 2");
    }

    #[test]
    fn test_output_sample_empty() {
        let sample = OutputSample::empty();
        assert!(sample.is_empty());
        assert!(!sample.truncated);
        assert!(sample.all_lines().is_empty());
    }

    #[test]
    fn test_diagnostic_level_conversion() {
        assert_eq!(DiagnosticLevel::from_u8(0), DiagnosticLevel::L0);
        assert_eq!(DiagnosticLevel::from_u8(1), DiagnosticLevel::L1);
        assert_eq!(DiagnosticLevel::from_u8(2), DiagnosticLevel::L2);
        assert_eq!(DiagnosticLevel::from_u8(3), DiagnosticLevel::L3);
        assert_eq!(DiagnosticLevel::from_u8(255), DiagnosticLevel::L3);

        assert_eq!(DiagnosticLevel::L0.as_u8(), 0);
        assert_eq!(DiagnosticLevel::L1.as_u8(), 1);
        assert_eq!(DiagnosticLevel::L2.as_u8(), 2);
        assert_eq!(DiagnosticLevel::L3.as_u8(), 3);
    }

    #[test]
    fn test_bundle_summary() {
        let classification = Classification::new(BlockedCategory::Interactive, 0.95);
        let bundle = HangEvidenceBundle::new(1234, classification)
            .with_diagnostic_level(DiagnosticLevel::L1);

        let summary = bundle.summary();
        assert!(summary.contains("1234"));
        assert!(summary.contains("TTY"));
        assert!(summary.contains("L1"));
        assert!(!summary.contains("degraded"));

        // Test with degradation
        let degraded = bundle.with_degradation("test");
        let summary = degraded.summary();
        assert!(summary.contains("degraded"));
    }
}
