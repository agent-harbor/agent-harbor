// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Runtime probe trait and diagnostic types.
//!
//! This module defines the `RuntimeProbe` trait for capturing diagnostic
//! information from specific runtime environments (Python, Node.js, JVM),
//! and the `RuntimeDiagnostic` struct for representing captured diagnostics.

use super::error::ProbeError;
use ah_proc_inspect::ProcessInfo;
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// The type of diagnostic information captured by a runtime probe.
///
/// Different runtimes provide different kinds of diagnostic output:
/// - Python can dump tracebacks via faulthandler
/// - Node.js can generate diagnostic reports with full heap and event loop info
/// - JVM can produce thread dumps showing all thread states
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DiagnosticType {
    /// Python faulthandler traceback output.
    ///
    /// Triggered by sending SIGUSR1 to a Python process that has
    /// enabled faulthandler. Produces a stack trace of all threads.
    ///
    /// See: https://docs.python.org/3/library/faulthandler.html
    Traceback,

    /// Node.js diagnostic report.
    ///
    /// Triggered by sending SIGUSR2 to a Node.js process or by calling
    /// `process.report.writeReport()`. Produces a JSON report with
    /// JavaScript call stacks, heap statistics, libuv handles, etc.
    ///
    /// See: https://nodejs.org/api/report.html
    DiagReport,

    /// JVM thread dump.
    ///
    /// Captured by running `jcmd <pid> Thread.print` or sending SIGQUIT
    /// to the JVM process. Shows all thread stack traces and lock info.
    ///
    /// See: https://docs.oracle.com/en/java/javase/17/docs/specs/man/jcmd.html
    ThreadDump,

    /// Custom diagnostic type for other runtimes.
    ///
    /// This allows extending the probe system to support additional
    /// runtimes without modifying the enum.
    Custom(String),
}

impl DiagnosticType {
    /// Returns a human-readable description of the diagnostic type.
    pub fn description(&self) -> &str {
        match self {
            DiagnosticType::Traceback => "Python faulthandler traceback",
            DiagnosticType::DiagReport => "Node.js diagnostic report",
            DiagnosticType::ThreadDump => "JVM thread dump",
            DiagnosticType::Custom(name) => name.as_str(),
        }
    }
}

/// Diagnostic information captured from a runtime-aware probe.
///
/// This struct contains the diagnostic output captured from a specific
/// runtime environment, along with metadata about the capture process.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeDiagnostic {
    /// The name of the runtime that produced this diagnostic.
    ///
    /// Examples: "python", "node", "jvm"
    pub runtime: String,

    /// The process ID that was probed.
    pub pid: u32,

    /// The type of diagnostic information captured.
    pub diagnostic_type: DiagnosticType,

    /// The captured diagnostic output.
    ///
    /// For Python, this is the faulthandler traceback output.
    /// For Node.js, this is the JSON diagnostic report content.
    /// For JVM, this is the thread dump output.
    pub content: String,

    /// Unix timestamp (seconds since epoch) when the diagnostic was captured.
    pub timestamp: u64,

    /// Whether the capture operation timed out.
    ///
    /// If true, the content may be incomplete or empty.
    pub timed_out: bool,
}

impl RuntimeDiagnostic {
    /// Creates a new runtime diagnostic.
    pub fn new(
        runtime: impl Into<String>,
        pid: u32,
        diagnostic_type: DiagnosticType,
        content: impl Into<String>,
    ) -> Self {
        Self {
            runtime: runtime.into(),
            pid,
            diagnostic_type,
            content: content.into(),
            timestamp: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0),
            timed_out: false,
        }
    }

    /// Creates a new runtime diagnostic that indicates a timeout occurred.
    pub fn timed_out(
        runtime: impl Into<String>,
        pid: u32,
        diagnostic_type: DiagnosticType,
    ) -> Self {
        Self {
            runtime: runtime.into(),
            pid,
            diagnostic_type,
            content: String::new(),
            timestamp: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0),
            timed_out: true,
        }
    }

    /// Returns whether this diagnostic contains useful content.
    ///
    /// Returns false if the capture timed out or the content is empty.
    pub fn has_content(&self) -> bool {
        !self.timed_out && !self.content.is_empty()
    }

    /// Returns the content length in bytes.
    pub fn content_len(&self) -> usize {
        self.content.len()
    }

    /// Returns a truncated preview of the content.
    ///
    /// Useful for logging without dumping the entire diagnostic.
    pub fn preview(&self, max_len: usize) -> &str {
        if self.content.len() <= max_len {
            &self.content
        } else {
            // Find a safe truncation point (don't break UTF-8)
            let mut end = max_len;
            while end > 0 && !self.content.is_char_boundary(end) {
                end -= 1;
            }
            &self.content[..end]
        }
    }
}

/// A trait for probing specific runtime environments to capture diagnostics.
///
/// Implementations of this trait provide runtime-specific functionality
/// for detecting whether a process is running a particular runtime and
/// capturing diagnostic information from it.
///
/// # Thread Safety
///
/// Implementations must be thread-safe (`Send + Sync`) because:
/// - Multiple probes may run concurrently
/// - Probes may be invoked from async contexts
/// - The probe registry may be shared across threads
///
/// # Timeout Handling
///
/// The `capture` method must respect its timeout parameter. If capturing
/// diagnostics takes longer than the timeout, the method should return
/// a `RuntimeDiagnostic` with `timed_out: true` or a `ProbeError::Timeout`.
///
/// # Platform Support
///
/// Signal-based probes (Python, Node.js) are only available on Unix systems.
/// Command-based probes (JVM via jcmd) may work on multiple platforms but
/// require the appropriate tools to be installed.
pub trait RuntimeProbe: Send + Sync {
    /// Returns the name of this probe.
    ///
    /// Examples: "python", "node", "jvm"
    fn name(&self) -> &str;

    /// Detects if this probe applies to the given process.
    ///
    /// This method should be fast and non-blocking. It typically examines
    /// the process's executable path to determine if it matches the expected
    /// runtime.
    ///
    /// # Arguments
    ///
    /// * `process` - Information about the process to check
    ///
    /// # Returns
    ///
    /// Returns `true` if this probe can capture diagnostics from the process.
    fn detect(&self, process: &ProcessInfo) -> bool;

    /// Captures diagnostic information from the target process.
    ///
    /// This method triggers the runtime's diagnostic mechanism and captures
    /// the output. The specific mechanism varies by runtime:
    ///
    /// - **Python**: Send SIGUSR1 to trigger faulthandler traceback
    /// - **Node.js**: Send SIGUSR2 to trigger diagnostic report generation
    /// - **JVM**: Run `jcmd <pid> Thread.print` to capture thread dump
    ///
    /// # Arguments
    ///
    /// * `pid` - The process ID to capture diagnostics from
    /// * `timeout` - Maximum time to spend on the capture operation
    ///
    /// # Returns
    ///
    /// Returns a `RuntimeDiagnostic` containing the captured output, or
    /// a `ProbeError` if the capture failed.
    ///
    /// # Platform Notes
    ///
    /// On non-Unix platforms, signal-based probes may return
    /// `ProbeError::CommandFailed` with an appropriate message.
    fn capture(&self, pid: u32, timeout: Duration) -> Result<RuntimeDiagnostic, ProbeError>;

    /// Whether [`Self::capture`] is **non-destructive** for `process`.
    ///
    /// Signal-based probes are only safe when the target has a handler for
    /// the signal: the default action of `SIGUSR1`/`SIGUSR2` is to terminate
    /// the process, so signalling a Python process without a registered
    /// `faulthandler` (or a Node.js process launched without
    /// `--report-on-signal`) would kill the command being diagnosed. An
    /// automatic caller — the diagnostic engine — only captures when this
    /// returns `true`; the default is `false`, so a probe must opt in.
    fn capture_is_safe(&self, process: &ProcessInfo) -> bool {
        let _ = process;
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_diagnostic_type_description() {
        assert_eq!(
            DiagnosticType::Traceback.description(),
            "Python faulthandler traceback"
        );
        assert_eq!(
            DiagnosticType::DiagReport.description(),
            "Node.js diagnostic report"
        );
        assert_eq!(DiagnosticType::ThreadDump.description(), "JVM thread dump");
        assert_eq!(
            DiagnosticType::Custom("ruby-backtrace".to_string()).description(),
            "ruby-backtrace"
        );
    }

    #[test]
    fn test_runtime_diagnostic_new() {
        let diag = RuntimeDiagnostic::new(
            "python",
            1234,
            DiagnosticType::Traceback,
            "Thread 1 (most recent call first):\n  File \"test.py\", line 10",
        );

        assert_eq!(diag.runtime, "python");
        assert_eq!(diag.pid, 1234);
        assert_eq!(diag.diagnostic_type, DiagnosticType::Traceback);
        assert!(!diag.timed_out);
        assert!(diag.has_content());
        assert!(diag.timestamp > 0);
    }

    #[test]
    fn test_runtime_diagnostic_timed_out() {
        let diag = RuntimeDiagnostic::timed_out("node", 5678, DiagnosticType::DiagReport);

        assert_eq!(diag.runtime, "node");
        assert_eq!(diag.pid, 5678);
        assert!(diag.timed_out);
        assert!(!diag.has_content());
        assert!(diag.content.is_empty());
    }

    #[test]
    fn test_runtime_diagnostic_preview() {
        let content = "This is a long diagnostic message that should be truncated";
        let diag = RuntimeDiagnostic::new("jvm", 9999, DiagnosticType::ThreadDump, content);

        // Preview shorter than content
        let preview = diag.preview(10);
        assert!(preview.len() <= 10);

        // Preview longer than content
        let preview = diag.preview(1000);
        assert_eq!(preview, content);
    }

    #[test]
    fn test_runtime_diagnostic_preview_utf8() {
        // Test with multi-byte UTF-8 characters
        let content = "Hello \u{1F600} World"; // Contains emoji
        let diag = RuntimeDiagnostic::new(
            "test",
            1,
            DiagnosticType::Custom("test".to_string()),
            content,
        );

        // Truncate at a point that would break the emoji
        let preview = diag.preview(8);
        // Should not panic and should be valid UTF-8
        assert!(preview.len() <= 8);
    }

    #[test]
    fn test_runtime_diagnostic_serialization() {
        let diag = RuntimeDiagnostic::new(
            "python",
            1234,
            DiagnosticType::Traceback,
            "stack trace here",
        );

        let json = serde_json::to_string(&diag);
        assert!(json.is_ok(), "Failed to serialize RuntimeDiagnostic");

        let json_str = match json {
            Ok(s) => s,
            Err(e) => panic!("Serialization failed: {}", e),
        };

        let deserialized: Result<RuntimeDiagnostic, _> = serde_json::from_str(&json_str);
        assert!(
            deserialized.is_ok(),
            "Failed to deserialize RuntimeDiagnostic"
        );

        if let Ok(restored) = deserialized {
            assert_eq!(restored.runtime, diag.runtime);
            assert_eq!(restored.pid, diag.pid);
            assert_eq!(restored.diagnostic_type, diag.diagnostic_type);
            assert_eq!(restored.content, diag.content);
            assert_eq!(restored.timed_out, diag.timed_out);
        }
    }

    #[test]
    fn test_diagnostic_type_serialization() {
        let types = vec![
            DiagnosticType::Traceback,
            DiagnosticType::DiagReport,
            DiagnosticType::ThreadDump,
            DiagnosticType::Custom("custom-type".to_string()),
        ];

        for dtype in &types {
            let json = serde_json::to_string(dtype);
            assert!(json.is_ok(), "Failed to serialize {:?}", dtype);

            let json_str = match json {
                Ok(s) => s,
                Err(_) => continue,
            };

            let deserialized: Result<DiagnosticType, _> = serde_json::from_str(&json_str);
            assert!(
                deserialized.is_ok(),
                "Failed to deserialize {:?} from JSON: {}",
                dtype,
                json_str
            );

            if let Ok(restored) = deserialized {
                assert_eq!(*dtype, restored, "Round-trip failed for {:?}", dtype);
            }
        }
    }
}
