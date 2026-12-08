// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Context overflow prevention for the anti-halting system.
//!
//! This crate provides the [`OutputGuard`] component which monitors command output
//! and prevents context overflow in agent systems. When output exceeds configured
//! limits, it captures head/tail samples and redirects excess to a file.
//!
//! # Overview
//!
//! Agents often execute commands that produce large amounts of output (build logs,
//! test results, recursive directory listings, etc.). This output can overflow
//! the agent's context window, causing:
//!
//! - Loss of important earlier context
//! - Degraded reasoning quality
//! - Increased token costs
//!
//! The output guard addresses this by:
//!
//! 1. Monitoring output in real-time
//! 2. Capturing the first N lines (head) and last M lines (tail)
//! 3. Redirecting excess output to a file
//! 4. Providing a summary with statistics and content analysis
//!
//! # Architecture
//!
//! The crate is organized into several modules:
//!
//! - [`buffer`]: Ring buffer for constant-memory tail tracking
//! - [`redirect`]: File redirection for excess output
//! - [`analysis`]: Content analysis (errors, warnings, patterns)
//! - [`summary`]: Output summary generation for agents
//! - [`guard`]: Main [`OutputGuard`] implementation
//!
//! # Quick Start
//!
//! ```no_run
//! use ah_output_guard::{OutputGuard, OutputGuardConfig};
//!
//! // Create a guard with default limits
//! let mut guard = OutputGuard::new(OutputGuardConfig::default());
//!
//! // Process output chunks as they arrive
//! guard.process(b"Building project...\n")?;
//! guard.process(b"Compiling main.rs\n")?;
//! // ... more output ...
//!
//! // Finish and get the summary
//! let summary = guard.finish();
//! println!("{}", summary.format_for_agent());
//! # Ok::<(), ah_output_guard::GuardError>(())
//! ```
//!
//! # Configuration
//!
//! The guard can be configured with various limits:
//!
//! ```
//! use ah_output_guard::OutputGuardConfig;
//! use std::path::PathBuf;
//!
//! let config = OutputGuardConfig::default()
//!     .with_max_lines(5_000)          // Trigger redirect after 5000 lines
//!     .with_max_bytes(512_000)        // Or after 500KB
//!     .with_head_lines(30)            // Keep first 30 lines
//!     .with_tail_lines(20)            // Keep last 20 lines
//!     .with_redirect_path(PathBuf::from("/tmp/output.log"));
//! ```
//!
//! # Command Warnings
//!
//! The crate provides early warning detection for commands likely to produce
//! excessive output:
//!
//! ```
//! use ah_output_guard::should_warn_command;
//!
//! let command = "ls -R /";
//! if let Some(warning) = should_warn_command(command) {
//!     println!("Warning: {}", warning);
//! }
//! ```
//!
//! # Content Analysis
//!
//! When output is truncated, the guard analyzes the content to provide
//! useful statistics:
//!
//! - Error and warning counts
//! - Stack trace detection
//! - Directory listing detection
//! - Progress output detection
//!
//! # Safety
//!
//! This crate is designed to never panic during output processing:
//!
//! - All error conditions use proper error types
//! - I/O errors cause graceful degradation
//! - Invalid UTF-8 is handled via lossy conversion
//!
//! The crate denies the use of `unwrap` and `expect` to enforce this.
//!
//! # Dependencies
//!
//! This is a standalone crate with minimal dependencies:
//!
//! - `serde` for serialization
//! - `thiserror` for error types
//!
//! It has no dependencies on other `ah-*` crates in the anti-halting system.

// Deny the panic-prone patterns (`specs/Agent-Anti-Halting.md` § "Safety
// Invariants" 1). Release builds use `panic = "abort"`, so a panic here would
// take down `ah` and the agent it hosts; these lints are what keeps the guard
// panic-free, since no `catch_unwind` around it can take effect in such a
// build. `string_slice` rejects byte-offset slicing of `&str`, which panics
// when the offset lands inside a multi-byte UTF-8 character (an em dash in
// agent output did exactly that); `indexing_slicing` rejects unchecked
// indexing of slices. Tests may index freely.
#![deny(clippy::unwrap_used, clippy::expect_used)]
#![cfg_attr(not(test), deny(clippy::string_slice, clippy::indexing_slicing))]

pub mod analysis;
pub mod buffer;
pub mod guard;
pub mod redirect;
pub mod retention;
pub mod summary;

// Re-export commonly used types for convenience
pub use analysis::ContentAnalysis;
pub use buffer::RingBuffer;
pub use guard::{GuardError, GuardResult, OutputGuard, OutputGuardConfig, default_redirect_dir};
pub use redirect::{FileRedirect, RedirectError, RedirectSummary, format_bytes};
pub use retention::{DEAD_WRITER_RETENTION, SweepReport, remove_at_exit, sweep_dead_writer_logs};
pub use summary::{OutputSummary, OutputSummaryBuilder};

/// Checks if a command is likely to produce excessive output.
///
/// This function examines the command string for patterns that commonly
/// result in very large outputs, allowing callers to warn users or
/// automatically apply stricter limits.
///
/// # Arguments
///
/// * `command` - The command string to check.
///
/// # Returns
///
/// Returns `Some(&str)` with a warning message if the command is likely
/// to produce excessive output, or `None` if no warning is needed.
///
/// # Examples
///
/// ```
/// use ah_output_guard::should_warn_command;
///
/// assert!(should_warn_command("ls -R /").is_some());
/// assert!(should_warn_command("find / -name '*.txt'").is_some());
/// assert!(should_warn_command("cat /dev/urandom").is_some());
/// assert!(should_warn_command("ls -la").is_none());
/// assert!(should_warn_command("echo hello").is_none());
/// ```
///
/// # Detected Patterns
///
/// The following patterns trigger warnings:
///
/// - `ls -R` or `ls -r`: Recursive directory listing
/// - `find /` without `-maxdepth`: Unbounded filesystem search
/// - `cat /dev/`: Reading device files (potentially infinite)
/// - `cat /proc/`: Reading proc filesystem (large outputs)
/// - `tail -f`: Following a file (infinite)
/// - `yes`: Infinite output
/// - `hexdump` or `xxd`: Binary to text (large outputs)
/// - `strings` on large files: Extracting strings (large outputs)
/// - `grep -r` without `--include`: Recursive grep
#[must_use]
pub fn should_warn_command(command: &str) -> Option<&'static str> {
    let lower = command.to_lowercase();

    // Recursive directory listing
    if lower.contains("ls -r") || lower.contains("ls -lr") || lower.contains("ls -alr") {
        return Some("Recursive directory listing may produce excessive output");
    }

    // Unbounded find
    if lower.contains("find /") && !lower.contains("-maxdepth") {
        return Some("Unbounded find may produce excessive output. Consider adding -maxdepth");
    }

    // Find with no path restriction starting from root
    if lower.starts_with("find /") && !lower.contains("-maxdepth") && !lower.contains(" -name ") {
        return Some("Find from root without filters may produce excessive output");
    }

    // Device file reading
    if lower.contains("cat /dev/") {
        // Allow some safe device files
        if lower.contains("/dev/null")
            || lower.contains("/dev/zero")
            || lower.contains("/dev/stdin")
            || lower.contains("/dev/stdout")
            || lower.contains("/dev/stderr")
        {
            return None;
        }
        return Some("Reading device files may produce infinite output");
    }

    // Proc filesystem reading
    if lower.contains("cat /proc/") {
        // Some proc files are fine
        if lower.contains("/proc/version")
            || lower.contains("/proc/uptime")
            || lower.contains("/proc/loadavg")
        {
            return None;
        }
        return Some("Reading /proc files may produce large output. Be specific about which file");
    }

    // Tail follow mode
    if lower.contains("tail -f") || lower.contains("tail --follow") {
        return Some("Following a file produces infinite output until interrupted");
    }

    // Infinite output commands
    if lower.starts_with("yes") || lower.contains("| yes") {
        return Some("'yes' command produces infinite output");
    }

    // Binary dump commands
    if (lower.contains("hexdump") || lower.contains("xxd") || lower.contains("od "))
        && !lower.contains("-n")
    {
        return Some(
            "Binary dump without byte limit may produce very large output. Consider adding -n",
        );
    }

    // Strings on potentially large files
    if lower.contains("strings") && (lower.contains("/bin/") || lower.contains("/usr/")) {
        return Some("Extracting strings from binaries may produce large output");
    }

    // Recursive grep without file filter
    if (lower.contains("grep -r") || lower.contains("grep -R")) && !lower.contains("--include") {
        return Some(
            "Recursive grep without --include may search many files and produce large output",
        );
    }

    // Git log without limit
    if lower.contains("git log") && !lower.contains("-n ") && !lower.contains("--max-count") {
        // This is often fine, but very old repos can have issues
        // Don't warn by default
    }

    // Tree command without limit
    if lower.starts_with("tree ") || lower == "tree" {
        // Check for -L (depth limit) flag - could be "-L 3" or "-L3"
        if !lower.contains("-l ") && !lower.contains("-l") {
            return Some(
                "'tree' without depth limit may produce very large output. Consider using -L",
            );
        }
    }

    // du without depth limit from root
    if lower.contains("du /") && !lower.contains("-d ") && !lower.contains("--max-depth") {
        return Some("'du' from root without depth limit may produce excessive output");
    }

    None
}

/// Checks if output appears to be stuck or looping.
///
/// This function analyzes recent output to detect patterns that suggest
/// a command is stuck in an infinite loop or producing repetitive output.
///
/// # Arguments
///
/// * `recent_lines` - The most recent lines of output to analyze.
/// * `check_window` - Number of lines to examine for repetition.
///
/// # Returns
///
/// Returns `true` if the output appears to be stuck or looping.
///
/// # Examples
///
/// ```
/// use ah_output_guard::appears_stuck;
///
/// // Clearly repeating
/// let lines = vec![
///     "Processing...".to_string(),
///     "Processing...".to_string(),
///     "Processing...".to_string(),
///     "Processing...".to_string(),
///     "Processing...".to_string(),
/// ];
/// assert!(appears_stuck(&lines, 5));
///
/// // Normal output
/// let lines = vec![
///     "Step 1 complete".to_string(),
///     "Step 2 complete".to_string(),
///     "Step 3 complete".to_string(),
/// ];
/// assert!(!appears_stuck(&lines, 3));
/// ```
#[must_use]
pub fn appears_stuck(recent_lines: &[String], check_window: usize) -> bool {
    if recent_lines.len() < check_window {
        return false;
    }

    // Check the last `check_window` lines
    let Some(window) = recent_lines.get(recent_lines.len().saturating_sub(check_window)..) else {
        return false;
    };
    let Some(first) = window.first() else {
        return false;
    };

    // Check if all lines in the window are identical
    let all_identical = window.iter().all(|line| line == first);

    if all_identical && check_window >= 3 {
        return true;
    }

    // Check for short repeating pattern (e.g., A, B, A, B, A, B); a trailing
    // partial repetition is ignored.
    if check_window >= 6 {
        let pattern_len = 2;
        if let Some(pattern) = window.get(..pattern_len) {
            if window.chunks_exact(pattern_len).all(|chunk| chunk == pattern) {
                return true;
            }
        }
    }

    // Check for lines that are very similar (e.g., progress without progress)
    // "Loading 50%", "Loading 50%", "Loading 50%"
    let unique_lines: std::collections::HashSet<_> = window.iter().collect();
    let uniqueness_ratio = unique_lines.len() as f64 / window.len() as f64;

    // If less than 20% of lines are unique, it's likely stuck
    if uniqueness_ratio < 0.2 && check_window >= 5 {
        return true;
    }

    false
}

/// Estimates how many lines an output will produce based on a sample.
///
/// This can be used to pre-emptively warn about large outputs before
/// the full command completes.
///
/// # Arguments
///
/// * `sample_bytes` - Number of bytes in the sample.
/// * `sample_lines` - Number of lines in the sample.
/// * `total_bytes_estimate` - Estimated total bytes (e.g., from `stat`).
///
/// # Returns
///
/// Estimated total number of lines.
#[must_use]
pub fn estimate_line_count(
    sample_bytes: usize,
    sample_lines: usize,
    total_bytes_estimate: usize,
) -> usize {
    if sample_bytes == 0 || sample_lines == 0 {
        return 0;
    }

    let bytes_per_line = sample_bytes / sample_lines;
    if bytes_per_line == 0 {
        return 0;
    }

    total_bytes_estimate / bytes_per_line
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_should_warn_recursive_ls() {
        assert!(should_warn_command("ls -R /home").is_some());
        assert!(should_warn_command("ls -lR /").is_some());
        assert!(should_warn_command("ls -alR").is_some());
        assert!(should_warn_command("ls -la").is_none());
    }

    #[test]
    fn test_should_warn_unbounded_find() {
        assert!(should_warn_command("find / -name '*.txt'").is_some());
        assert!(should_warn_command("find /home -type f").is_some());
        assert!(should_warn_command("find . -maxdepth 2 -name '*.rs'").is_none());
    }

    #[test]
    fn test_should_warn_device_files() {
        assert!(should_warn_command("cat /dev/urandom").is_some());
        assert!(should_warn_command("cat /dev/random").is_some());
        // Safe device files
        assert!(should_warn_command("cat /dev/null").is_none());
        assert!(should_warn_command("cat /dev/stdin").is_none());
    }

    #[test]
    fn test_should_warn_proc_files() {
        assert!(should_warn_command("cat /proc/meminfo").is_some());
        // Safe proc files
        assert!(should_warn_command("cat /proc/version").is_none());
        assert!(should_warn_command("cat /proc/uptime").is_none());
    }

    #[test]
    fn test_should_warn_tail_follow() {
        assert!(should_warn_command("tail -f /var/log/syslog").is_some());
        assert!(should_warn_command("tail --follow /var/log/messages").is_some());
        assert!(should_warn_command("tail -n 100 /var/log/syslog").is_none());
    }

    #[test]
    fn test_should_warn_yes_command() {
        assert!(should_warn_command("yes").is_some());
        assert!(should_warn_command("echo test | yes").is_some());
    }

    #[test]
    fn test_should_warn_binary_dump() {
        assert!(should_warn_command("hexdump /bin/bash").is_some());
        assert!(should_warn_command("xxd /usr/bin/ls").is_some());
        assert!(should_warn_command("hexdump -n 1000 file").is_none());
    }

    #[test]
    fn test_should_warn_recursive_grep() {
        assert!(should_warn_command("grep -r pattern /").is_some());
        assert!(should_warn_command("grep -R error /var").is_some());
        assert!(should_warn_command("grep -r --include='*.txt' pattern /").is_none());
    }

    #[test]
    fn test_should_warn_tree() {
        assert!(should_warn_command("tree /").is_some());
        assert!(should_warn_command("tree").is_some());
        assert!(should_warn_command("tree -L 3 /home").is_none());
    }

    #[test]
    fn test_should_warn_du() {
        assert!(should_warn_command("du /").is_some());
        assert!(should_warn_command("du -d 2 /home").is_none());
        assert!(should_warn_command("du --max-depth=2 /var").is_none());
    }

    #[test]
    fn test_safe_commands() {
        assert!(should_warn_command("ls -la").is_none());
        assert!(should_warn_command("echo hello").is_none());
        assert!(should_warn_command("pwd").is_none());
        assert!(should_warn_command("date").is_none());
        assert!(should_warn_command("whoami").is_none());
    }

    #[test]
    fn test_appears_stuck_identical_lines() {
        let lines = vec![
            "Loading...".to_string(),
            "Loading...".to_string(),
            "Loading...".to_string(),
            "Loading...".to_string(),
            "Loading...".to_string(),
        ];
        assert!(appears_stuck(&lines, 5));
    }

    #[test]
    fn test_appears_stuck_pattern() {
        let lines = vec![
            "A".to_string(),
            "B".to_string(),
            "A".to_string(),
            "B".to_string(),
            "A".to_string(),
            "B".to_string(),
        ];
        assert!(appears_stuck(&lines, 6));
    }

    #[test]
    fn test_appears_stuck_low_uniqueness() {
        // 10 lines with only 1 unique line = 10% uniqueness (< 20% threshold)
        let lines = vec![
            "Processing...".to_string(),
            "Processing...".to_string(),
            "Processing...".to_string(),
            "Processing...".to_string(),
            "Processing...".to_string(),
            "Processing...".to_string(),
            "Processing...".to_string(),
            "Processing...".to_string(),
            "Processing...".to_string(),
            "Processing...".to_string(),
        ];
        assert!(appears_stuck(&lines, 10));
    }

    #[test]
    fn test_appears_stuck_normal_output() {
        let lines = vec![
            "Step 1: Initialize".to_string(),
            "Step 2: Load config".to_string(),
            "Step 3: Connect".to_string(),
            "Step 4: Process".to_string(),
            "Step 5: Complete".to_string(),
        ];
        assert!(!appears_stuck(&lines, 5));
    }

    #[test]
    fn test_appears_stuck_too_few_lines() {
        let lines = vec!["Same".to_string(), "Same".to_string()];
        assert!(!appears_stuck(&lines, 5));
    }

    #[test]
    fn test_estimate_line_count() {
        // 100 bytes, 10 lines = 10 bytes per line
        // 1000 total bytes = 100 lines
        assert_eq!(estimate_line_count(100, 10, 1000), 100);

        // Edge cases
        assert_eq!(estimate_line_count(0, 10, 1000), 0);
        assert_eq!(estimate_line_count(100, 0, 1000), 0);
    }

    #[test]
    fn test_reexports() {
        // Verify all expected types are exported
        let _config = OutputGuardConfig::default();
        let _guard = OutputGuard::new(OutputGuardConfig::default());
        let _buffer = RingBuffer::new(10);
        let _analysis = ContentAnalysis::default();
        let _summary = OutputSummary::empty();
        let _builder = OutputSummaryBuilder::new(5, 3);

        // Error types
        let _: Option<GuardError> = None;
        let _: Option<RedirectError> = None;

        // Functions
        let _ = should_warn_command("test");
        let _ = appears_stuck(&[], 5);
        let _ = estimate_line_count(100, 10, 1000);
        let _ = format_bytes(1024);
    }

    #[test]
    fn test_integration_full_workflow() {
        use tempfile::TempDir;

        let temp_dir = TempDir::new().ok();
        if let Some(dir) = temp_dir {
            let redirect_path = dir.path().join("test-integration.log");

            let config = OutputGuardConfig::default()
                .with_max_lines(10)
                .with_head_lines(3)
                .with_tail_lines(3)
                .with_redirect_path(redirect_path.clone());

            let mut guard = OutputGuard::new(config);

            // Process output that will exceed limits
            for i in 0..50 {
                let line = format!("Build step {i}: compiling module_{i}.rs\n");
                guard.process(line.as_bytes()).ok();
            }

            // Also add some errors and warnings
            guard.process(b"warning: unused variable 'x'\n").ok();
            guard.process(b"error: cannot find module 'missing'\n").ok();

            let summary = guard.finish();

            // Verify summary
            assert!(summary.truncated);
            assert!(summary.redirect_path.is_some());
            assert_eq!(summary.redirect_path, Some(redirect_path.clone()));

            // Verify head lines were captured (first 3 lines)
            assert_eq!(summary.head_lines.len(), 3);
            // The first lines should be from our loop
            assert!(summary.head_lines[0].contains("Build step"));

            // Verify tail lines were captured (last 3 lines)
            assert_eq!(summary.tail_lines.len(), 3);
            // The last line should be the error message
            assert!(summary.tail_lines[2].contains("error:"));

            // Verify file exists
            assert!(redirect_path.exists());

            // Verify formatted output
            let formatted = summary.format_for_agent();
            assert!(formatted.contains("truncated"));
            assert!(formatted.contains("HEAD"));
            assert!(formatted.contains("TAIL"));
        }
    }
}
