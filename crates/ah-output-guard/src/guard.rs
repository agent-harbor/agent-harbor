// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Main output guard implementation.
//!
//! This module provides [`OutputGuard`], the core component for context overflow
//! prevention. It monitors output streams, captures head/tail samples, and
//! redirects excess output to files.
//!
//! # Overview
//!
//! The output guard operates in three modes:
//!
//! 1. **Buffered**: Output is within limits, being accumulated
//! 2. **Passthrough**: Output completed within limits, passed through unchanged
//! 3. **Redirected**: Output exceeded limits, redirected to a file
//!
//! # Usage
//!
//! ```no_run
//! use ah_output_guard::{OutputGuard, OutputGuardConfig};
//!
//! let config = OutputGuardConfig::default();
//! let mut guard = OutputGuard::new(config);
//!
//! // Process output chunks
//! let result = guard.process(b"Some output data\n");
//! // ... process more chunks ...
//!
//! // Finish and get summary
//! let summary = guard.finish();
//! println!("{}", summary.format_for_agent());
//! ```
//!
//! # Limits
//!
//! The guard enforces multiple limits:
//!
//! - **Line limit**: Maximum number of lines before redirecting
//! - **Byte limit**: Maximum bytes before redirecting
//! - **Line rate limit**: Maximum lines per second (not currently enforced)
//!
//! When any limit is exceeded, the guard transitions to redirect mode and
//! writes remaining output to a file.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::analysis::ContentAnalysis;
use crate::buffer::RingBuffer;
use crate::redirect::{FileRedirect, RedirectError};
use crate::retention;
use crate::summary::OutputSummary;

/// Configuration for the output guard.
///
/// All limits have sensible defaults suitable for typical agent contexts.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OutputGuardConfig {
    /// Maximum number of lines before triggering redirect.
    /// Default: 10,000
    pub max_lines: usize,

    /// Maximum bytes before triggering redirect.
    /// Default: 1MB (1,048,576 bytes)
    pub max_bytes: usize,

    /// Maximum lines per second (rate limiting).
    /// Default: 1,000 lines/sec
    /// Note: Rate limiting is tracked but not currently enforced.
    pub line_rate_limit: usize,

    /// Number of head lines to preserve when truncating.
    /// Default: 20
    pub head_lines: usize,

    /// Number of tail lines to preserve when truncating.
    /// Default: 10
    pub tail_lines: usize,

    /// Path for redirect file. If None, a path is generated in
    /// [`redirect_dir`](Self::redirect_dir).
    pub redirect_path: Option<PathBuf>,

    /// Directory for generated redirect logs (`output-guard-<pid>-<millis>.log`),
    /// which the guard also sweeps for dead writers' logs
    /// ([`crate::retention`]); it is created if missing. Default:
    /// [`default_redirect_dir`], under the user's cache directory rather than
    /// `/tmp`, which is RAM on hosts where it is a tmpfs.
    #[serde(default)]
    pub redirect_dir: Option<PathBuf>,

    /// Where builds before the logs moved out of `/tmp` wrote them. Starting a
    /// log sweeps it for dead writers' logs too, so they do not outlive the
    /// move. Not configurable; tests point it elsewhere.
    #[serde(skip, default = "default_legacy_redirect_dir")]
    pub(crate) legacy_redirect_dir: Option<PathBuf>,

    /// Most bytes a redirect log keeps on disk; past it the log keeps the
    /// latest output ([`FileRedirect::create_capped`]).
    /// Default: 64 MiB.
    #[serde(default = "default_max_redirect_file_bytes")]
    pub max_redirect_file_bytes: usize,

    /// Most bytes one process's generated logs keep on disk together. Starting
    /// a log removes the process's own oldest finished logs until they fit
    /// ([`retention::trim_own_logs`]), so a long-lived session cannot fill a
    /// shared `/tmp` one capped log at a time.
    /// Default: 256 MiB.
    #[serde(default = "default_max_redirect_bytes_per_writer")]
    pub max_redirect_bytes_per_writer: usize,
}

/// Where generated redirect logs go unless [`OutputGuardConfig::redirect_dir`]
/// says otherwise: `agent-harbor/output-guard` in the user's cache directory
/// (`${XDG_CACHE_HOME:-$HOME/.cache}`; `%LOCALAPPDATA%` on Windows), or the
/// system temporary directory when neither is set.
///
/// Not `/tmp`: on a host whose `/tmp` is a tmpfs the logs take RAM and count
/// against a per-user quota there, which failed other builds' writes.
#[must_use]
pub fn default_redirect_dir() -> PathBuf {
    redirect_dir_from(|name| std::env::var_os(name))
}

/// [`default_redirect_dir`] for the environment `var` reads.
fn redirect_dir_from(var: impl Fn(&str) -> Option<OsString>) -> PathBuf {
    let absolute = |name: &str| var(name).map(PathBuf::from).filter(|dir| dir.is_absolute());
    let cache = if cfg!(windows) {
        absolute("LOCALAPPDATA")
    } else {
        absolute("XDG_CACHE_HOME").or_else(|| absolute("HOME").map(|home| home.join(".cache")))
    };
    match cache {
        Some(cache) => cache.join("agent-harbor").join("output-guard"),
        None => std::env::temp_dir(),
    }
}

fn default_legacy_redirect_dir() -> Option<PathBuf> {
    cfg!(unix).then(|| PathBuf::from("/tmp"))
}

/// Creates `dir` and its missing parents, readable only by this user on Unix:
/// the logs hold commands' output.
fn create_log_dir(dir: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)
}

fn default_max_redirect_file_bytes() -> usize {
    64 * 1024 * 1024
}

fn default_max_redirect_bytes_per_writer() -> usize {
    256 * 1024 * 1024
}

impl Default for OutputGuardConfig {
    fn default() -> Self {
        Self {
            max_lines: 10_000,
            max_bytes: 1_048_576, // 1MB
            line_rate_limit: 1_000,
            head_lines: 20,
            tail_lines: 10,
            redirect_path: None,
            redirect_dir: None,
            legacy_redirect_dir: default_legacy_redirect_dir(),
            max_redirect_file_bytes: default_max_redirect_file_bytes(),
            max_redirect_bytes_per_writer: default_max_redirect_bytes_per_writer(),
        }
    }
}

impl OutputGuardConfig {
    /// Creates a new configuration with default values.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the maximum number of lines.
    #[must_use]
    pub fn with_max_lines(mut self, max_lines: usize) -> Self {
        self.max_lines = max_lines;
        self
    }

    /// Sets the maximum number of bytes.
    #[must_use]
    pub fn with_max_bytes(mut self, max_bytes: usize) -> Self {
        self.max_bytes = max_bytes;
        self
    }

    /// Sets the number of head lines to preserve.
    #[must_use]
    pub fn with_head_lines(mut self, head_lines: usize) -> Self {
        self.head_lines = head_lines;
        self
    }

    /// Sets the number of tail lines to preserve.
    #[must_use]
    pub fn with_tail_lines(mut self, tail_lines: usize) -> Self {
        self.tail_lines = tail_lines;
        self
    }

    /// Sets the redirect path for excess output.
    #[must_use]
    pub fn with_redirect_path(mut self, path: PathBuf) -> Self {
        self.redirect_path = Some(path);
        self
    }

    /// Sets the directory for generated redirect logs.
    #[must_use]
    pub fn with_redirect_dir(mut self, dir: PathBuf) -> Self {
        self.redirect_dir = Some(dir);
        self
    }

    /// Sets the most bytes a redirect log keeps on disk.
    #[must_use]
    pub fn with_max_redirect_file_bytes(mut self, max_bytes: usize) -> Self {
        self.max_redirect_file_bytes = max_bytes;
        self
    }

    /// Sets the most bytes one process's generated logs keep on disk together.
    #[must_use]
    pub fn with_max_redirect_bytes_per_writer(mut self, max_bytes: usize) -> Self {
        self.max_redirect_bytes_per_writer = max_bytes;
        self
    }

    /// Creates a configuration optimized for small outputs.
    ///
    /// Lower limits for testing or constrained environments.
    #[must_use]
    pub fn small() -> Self {
        Self {
            max_lines: 100,
            max_bytes: 10_240, // 10KB
            line_rate_limit: 100,
            head_lines: 5,
            tail_lines: 5,
            redirect_path: None,
            redirect_dir: None,
            legacy_redirect_dir: default_legacy_redirect_dir(),
            max_redirect_file_bytes: default_max_redirect_file_bytes(),
            max_redirect_bytes_per_writer: default_max_redirect_bytes_per_writer(),
        }
    }

    /// Creates a configuration optimized for large outputs.
    ///
    /// Higher limits for build logs, test output, etc.
    #[must_use]
    pub fn large() -> Self {
        Self {
            max_lines: 100_000,
            max_bytes: 10_485_760, // 10MB
            line_rate_limit: 10_000,
            head_lines: 50,
            tail_lines: 25,
            redirect_path: None,
            redirect_dir: None,
            legacy_redirect_dir: default_legacy_redirect_dir(),
            max_redirect_file_bytes: default_max_redirect_file_bytes(),
            max_redirect_bytes_per_writer: default_max_redirect_bytes_per_writer(),
        }
    }
}

/// Internal state of the output guard.
#[derive(Debug)]
enum GuardState {
    /// Accumulating output, checking limits.
    Buffering {
        /// Head lines collected so far.
        head_lines: Vec<String>,
        /// Maximum head lines to collect.
        head_capacity: usize,
        /// Total lines seen.
        total_lines: usize,
        /// Total bytes seen.
        total_bytes: usize,
        /// Buffer for incomplete line at end of chunk.
        partial_line: String,
    },
    /// Limits exceeded, redirecting to file.
    Redirecting {
        /// Head lines captured before redirect (preserved from buffering state).
        head_lines: Vec<String>,
        /// File redirect handle.
        redirect: FileRedirect,
        /// Ring buffer for tail lines.
        tail_buffer: RingBuffer,
        /// Buffer for incomplete line at end of chunk.
        partial_line: String,
        /// Total lines processed.
        total_lines: usize,
        /// Total bytes processed.
        total_bytes: usize,
        /// Redirect file path.
        redirect_path: PathBuf,
    },
    /// Finished processing (after finish() called).
    Finished,
    /// Guard entered degraded mode due to I/O error.
    Degraded {
        /// Head lines collected before error.
        head_lines: Vec<String>,
        /// Total lines.
        total_lines: usize,
        /// Total bytes.
        total_bytes: usize,
        /// The error that caused degradation.
        error_message: String,
    },
}

/// Errors that can occur during output guard operations.
#[derive(Debug, Error)]
pub enum GuardError {
    /// Failed to create redirect file.
    #[error("failed to create redirect file: {0}")]
    RedirectCreation(#[from] RedirectError),

    /// Guard was already finished.
    #[error("output guard has already been finished")]
    AlreadyFinished,

    /// I/O error during processing.
    #[error("I/O error during processing: {0}")]
    IoError(String),
}

/// Result of processing a chunk of output.
#[derive(Debug)]
pub enum GuardResult {
    /// Output passed through unchanged (still within limits).
    Passthrough(Vec<u8>),

    /// Output was redirected, threshold crossed.
    Redirected {
        /// Summary of the transition.
        summary: String,
        /// Path to the redirect file.
        redirect_path: PathBuf,
    },

    /// Still accumulating, within limits.
    Buffered,
}

/// Output guard for context overflow prevention.
///
/// The guard monitors output and automatically redirects to a file when
/// configured limits are exceeded. It preserves head and tail samples
/// for agent context.
///
/// # Thread Safety
///
/// This type is not thread-safe. For concurrent access, use external
/// synchronization or process output from a single thread.
///
/// # Panic Safety
///
/// This implementation is designed to never panic during normal operation.
/// All error conditions are handled gracefully through the [`GuardError`] type
/// or by transitioning to degraded mode.
pub struct OutputGuard {
    /// Guard configuration.
    config: OutputGuardConfig,
    /// Internal state.
    state: GuardState,
    /// Start time for rate limiting calculations.
    start_time: Instant,
    /// Total bytes processed (for rate tracking).
    bytes_processed: usize,
    /// Total lines processed (for rate tracking).
    lines_processed: usize,
}

impl OutputGuard {
    /// Creates a new output guard with the specified configuration.
    ///
    /// # Arguments
    ///
    /// * `config` - The guard configuration.
    ///
    /// # Example
    ///
    /// ```
    /// use ah_output_guard::{OutputGuard, OutputGuardConfig};
    ///
    /// let guard = OutputGuard::new(OutputGuardConfig::default());
    /// ```
    #[must_use]
    pub fn new(config: OutputGuardConfig) -> Self {
        Self {
            state: GuardState::Buffering {
                head_lines: Vec::with_capacity(config.head_lines),
                head_capacity: config.head_lines,
                total_lines: 0,
                total_bytes: 0,
                partial_line: String::new(),
            },
            config,
            start_time: Instant::now(),
            bytes_processed: 0,
            lines_processed: 0,
        }
    }

    /// Creates a new output guard with default configuration.
    #[must_use]
    pub fn with_defaults() -> Self {
        Self::new(OutputGuardConfig::default())
    }

    /// Processes a chunk of output data.
    ///
    /// This method should be called for each chunk of output received.
    /// It handles line splitting, limit checking, and redirection.
    ///
    /// # Arguments
    ///
    /// * `chunk` - The output data to process.
    ///
    /// # Returns
    ///
    /// A [`GuardResult`] indicating how the output was handled.
    ///
    /// # Errors
    ///
    /// Returns [`GuardError`] if the guard has been finished or if
    /// there's an I/O error that couldn't be recovered from.
    ///
    /// # Example
    ///
    /// ```
    /// use ah_output_guard::{OutputGuard, OutputGuardConfig};
    ///
    /// let mut guard = OutputGuard::new(OutputGuardConfig::default());
    /// let result = guard.process(b"Hello, world!\n");
    /// ```
    pub fn process(&mut self, chunk: &[u8]) -> Result<GuardResult, GuardError> {
        // Update byte tracking
        self.bytes_processed = self.bytes_processed.saturating_add(chunk.len());

        match &mut self.state {
            GuardState::Buffering { .. } => self.process_buffering(chunk),
            GuardState::Redirecting { .. } => self.process_redirecting(chunk),
            GuardState::Finished => Err(GuardError::AlreadyFinished),
            GuardState::Degraded { total_bytes, .. } => {
                // In degraded mode, just track bytes
                *total_bytes = total_bytes.saturating_add(chunk.len());
                Ok(GuardResult::Buffered)
            }
        }
    }

    /// Processes a chunk while in buffering mode.
    fn process_buffering(&mut self, chunk: &[u8]) -> Result<GuardResult, GuardError> {
        // Extract current state (we'll put it back or transform it)
        let (mut head_lines, head_capacity, mut total_lines, mut total_bytes, mut partial_line) =
            if let GuardState::Buffering {
                head_lines,
                head_capacity,
                total_lines,
                total_bytes,
                partial_line,
            } = std::mem::replace(&mut self.state, GuardState::Finished)
            {
                (
                    head_lines,
                    head_capacity,
                    total_lines,
                    total_bytes,
                    partial_line,
                )
            } else {
                // This shouldn't happen, but handle gracefully
                return Ok(GuardResult::Buffered);
            };

        // Convert chunk to string (handling invalid UTF-8 gracefully)
        let chunk_str = String::from_utf8_lossy(chunk);

        // Combine with any partial line from previous chunk
        partial_line.push_str(&chunk_str);

        // Update byte count
        total_bytes = total_bytes.saturating_add(chunk.len());

        // Process complete lines, keeping any incomplete line for next chunk
        let (complete, incomplete) = split_complete_lines(&partial_line);
        for line in complete {
            // Add to head if we have room
            if head_lines.len() < head_capacity {
                head_lines.push(line.to_string());
            }

            total_lines += 1;
            self.lines_processed += 1;
        }
        let remaining = incomplete.to_string();

        // Check if we need to transition to redirect mode
        let should_redirect =
            total_lines > self.config.max_lines || total_bytes > self.config.max_bytes;

        if should_redirect {
            // Transition to redirect mode
            match self.start_redirect(&head_lines, total_lines, total_bytes, remaining) {
                Ok((redirect, tail_buffer, partial, redirect_path)) => {
                    let path = redirect_path.clone();
                    self.state = GuardState::Redirecting {
                        head_lines,
                        redirect,
                        tail_buffer,
                        partial_line: partial,
                        total_lines,
                        total_bytes,
                        redirect_path,
                    };
                    Ok(GuardResult::Redirected {
                        summary: format!(
                            "Output exceeded limits ({} lines, {} bytes), redirecting to file",
                            total_lines, total_bytes
                        ),
                        redirect_path: path,
                    })
                }
                Err(e) => {
                    // Fall back to degraded mode
                    self.state = GuardState::Degraded {
                        head_lines,
                        total_lines,
                        total_bytes,
                        error_message: e.to_string(),
                    };
                    Ok(GuardResult::Buffered)
                }
            }
        } else {
            // Stay in buffering mode
            self.state = GuardState::Buffering {
                head_lines,
                head_capacity,
                total_lines,
                total_bytes,
                partial_line: remaining,
            };
            Ok(GuardResult::Buffered)
        }
    }

    /// Starts redirect mode, creating the redirect file.
    fn start_redirect(
        &self,
        _head_lines: &[String],
        _total_lines: usize,
        _total_bytes: usize,
        partial_line: String,
    ) -> Result<(FileRedirect, RingBuffer, String, PathBuf), RedirectError> {
        let max_bytes = self.config.max_redirect_file_bytes;
        let (redirect, redirect_path) = match &self.config.redirect_path {
            Some(path) => (FileRedirect::create_capped(path, max_bytes)?, path.clone()),
            None => {
                // A generated log is this process's to clean up: sweep the
                // dead writers' logs, make room within this process's budget,
                // and remove the new log at exit.
                let dir = match &self.config.redirect_dir {
                    Some(dir) => {
                        create_log_dir(dir).map_err(|source| RedirectError::CreateFailed {
                            path: dir.clone(),
                            source,
                        })?;
                        dir.clone()
                    }
                    None => {
                        let dir = default_redirect_dir();
                        match create_log_dir(&dir) {
                            Ok(()) => dir,
                            Err(_) => std::env::temp_dir(),
                        }
                    }
                };
                let now = SystemTime::now();
                retention::sweep_dead_writer_logs(&dir, now);
                if let Some(legacy) =
                    self.config.legacy_redirect_dir.as_ref().filter(|l| **l != dir)
                {
                    retention::sweep_dead_writer_logs(legacy, now);
                }
                retention::trim_own_logs(
                    &dir,
                    u64::try_from(self.config.max_redirect_bytes_per_writer).unwrap_or(u64::MAX),
                    u64::try_from(max_bytes).unwrap_or(u64::MAX),
                );
                let path = generate_temp_path(&dir);
                let mut redirect = FileRedirect::create_capped(&path, max_bytes)?;
                redirect.mark_active();
                retention::remove_at_exit(path.clone());
                (redirect, path)
            }
        };

        // Create tail buffer
        let tail_buffer = RingBuffer::new(self.config.tail_lines);

        Ok((redirect, tail_buffer, partial_line, redirect_path))
    }

    /// Processes a chunk while in redirect mode.
    fn process_redirecting(&mut self, chunk: &[u8]) -> Result<GuardResult, GuardError> {
        // Extract current state
        let (
            head_lines,
            mut redirect,
            mut tail_buffer,
            mut partial_line,
            mut total_lines,
            mut total_bytes,
            redirect_path,
        ) = if let GuardState::Redirecting {
            head_lines,
            redirect,
            tail_buffer,
            partial_line,
            total_lines,
            total_bytes,
            redirect_path,
        } = std::mem::replace(&mut self.state, GuardState::Finished)
        {
            (
                head_lines,
                redirect,
                tail_buffer,
                partial_line,
                total_lines,
                total_bytes,
                redirect_path,
            )
        } else {
            return Ok(GuardResult::Buffered);
        };

        // Write chunk to redirect file
        match redirect.write(chunk) {
            Ok(written) => {
                total_bytes = total_bytes.saturating_add(written);
            }
            Err(e) => {
                // Transition to degraded mode on I/O error
                self.state = GuardState::Degraded {
                    head_lines,
                    total_lines,
                    total_bytes,
                    error_message: e.to_string(),
                };
                return Ok(GuardResult::Buffered);
            }
        }

        // Process lines for tail buffer
        let chunk_str = String::from_utf8_lossy(chunk);
        partial_line.push_str(&chunk_str);

        let (complete, incomplete) = split_complete_lines(&partial_line);
        for line in complete {
            tail_buffer.push(line.to_string());
            total_lines += 1;
            self.lines_processed += 1;
        }
        let remaining = incomplete.to_string();

        // Restore state
        self.state = GuardState::Redirecting {
            head_lines,
            redirect,
            tail_buffer,
            partial_line: remaining,
            total_lines,
            total_bytes,
            redirect_path,
        };

        Ok(GuardResult::Buffered)
    }

    /// Finishes processing and returns the output summary.
    ///
    /// This method must be called after all output has been processed.
    /// It handles any remaining partial line and generates the final summary.
    ///
    /// # Returns
    ///
    /// An [`OutputSummary`] containing the head/tail samples and statistics.
    ///
    /// # Example
    ///
    /// ```
    /// use ah_output_guard::{OutputGuard, OutputGuardConfig};
    ///
    /// let mut guard = OutputGuard::new(OutputGuardConfig::default());
    /// guard.process(b"Some output\n");
    /// let summary = guard.finish();
    /// ```
    #[must_use]
    pub fn finish(mut self) -> OutputSummary {
        match std::mem::replace(&mut self.state, GuardState::Finished) {
            GuardState::Buffering {
                mut head_lines,
                total_lines,
                total_bytes,
                partial_line,
                ..
            } => {
                // Handle any remaining partial line
                let final_lines = if !partial_line.is_empty() {
                    head_lines.push(partial_line);
                    total_lines + 1
                } else {
                    total_lines
                };

                let content_analysis = ContentAnalysis::analyze(&head_lines);

                OutputSummary {
                    head_lines,
                    tail_lines: Vec::new(),
                    total_lines: final_lines,
                    total_bytes,
                    truncated: false,
                    redirect_path: None,
                    content_analysis,
                }
            }
            GuardState::Redirecting {
                head_lines,
                redirect,
                mut tail_buffer,
                partial_line,
                total_lines,
                total_bytes,
                redirect_path,
            } => {
                // Handle any remaining partial line
                let final_lines = if !partial_line.is_empty() {
                    tail_buffer.push(partial_line);
                    total_lines + 1
                } else {
                    total_lines
                };

                // Finish redirect file (ignore errors at this point)
                let _ = redirect.finish();

                // Analyze head + tail for content analysis
                let mut all_sample: Vec<String> = head_lines.clone();
                all_sample.extend(tail_buffer.lines().cloned());
                let content_analysis = ContentAnalysis::analyze(&all_sample);

                OutputSummary {
                    head_lines,
                    tail_lines: tail_buffer.into_vec(),
                    total_lines: final_lines,
                    total_bytes,
                    truncated: true,
                    redirect_path: Some(redirect_path),
                    content_analysis,
                }
            }
            GuardState::Finished => OutputSummary::empty(),
            GuardState::Degraded {
                mut head_lines,
                total_lines,
                total_bytes,
                error_message,
            } => {
                // Add error information to head lines
                head_lines.push(format!("[Guard degraded: {error_message}]"));

                let content_analysis = ContentAnalysis::analyze(&head_lines);

                OutputSummary {
                    head_lines,
                    tail_lines: Vec::new(),
                    total_lines,
                    total_bytes,
                    truncated: true,
                    redirect_path: None,
                    content_analysis,
                }
            }
        }
    }

    /// Returns true if the guard has exceeded its limits.
    #[must_use]
    pub fn is_redirecting(&self) -> bool {
        matches!(self.state, GuardState::Redirecting { .. })
    }

    /// Returns true if the guard is in degraded mode due to an error.
    #[must_use]
    pub fn is_degraded(&self) -> bool {
        matches!(self.state, GuardState::Degraded { .. })
    }

    /// Returns the total bytes processed so far.
    #[must_use]
    pub fn bytes_processed(&self) -> usize {
        self.bytes_processed
    }

    /// Returns the total lines processed so far.
    #[must_use]
    pub fn lines_processed(&self) -> usize {
        self.lines_processed
    }

    /// Returns the elapsed time since the guard was created.
    #[must_use]
    pub fn elapsed(&self) -> std::time::Duration {
        self.start_time.elapsed()
    }

    /// Returns a reference to the guard configuration.
    #[must_use]
    pub fn config(&self) -> &OutputGuardConfig {
        &self.config
    }
}

/// Splits `buffered` into its complete (`\n`-terminated) lines, without the
/// terminator, and the trailing incomplete line that waits for the next chunk.
///
/// The split happens on `char` boundaries only (`rsplit_once` and `split`
/// search for a `char`), so no byte offset can fall inside a multi-byte
/// UTF-8 character.
fn split_complete_lines(buffered: &str) -> (Vec<&str>, &str) {
    match buffered.rsplit_once('\n') {
        Some((complete, incomplete)) => (complete.split('\n').collect(), incomplete),
        None => (Vec::new(), buffered),
    }
}

/// Generates a redirect log path in `dir`, named for this process (the log's
/// writer) and the current time.
fn generate_temp_path(dir: &Path) -> PathBuf {
    let timestamp =
        SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    dir.join(retention::log_name(std::process::id(), timestamp))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_new_guard() {
        let guard = OutputGuard::new(OutputGuardConfig::default());
        assert!(!guard.is_redirecting());
        assert!(!guard.is_degraded());
        assert_eq!(guard.bytes_processed(), 0);
        assert_eq!(guard.lines_processed(), 0);
    }

    #[test]
    fn test_with_defaults() {
        let guard = OutputGuard::with_defaults();
        assert_eq!(guard.config().max_lines, 10_000);
        assert_eq!(guard.config().max_bytes, 1_048_576);
    }

    #[test]
    fn test_process_small_output() {
        let mut guard = OutputGuard::new(OutputGuardConfig::default());

        let result = guard.process(b"Hello, world!\n");
        assert!(result.is_ok());

        let summary = guard.finish();
        assert!(!summary.truncated);
        assert_eq!(summary.total_lines, 1);
        assert_eq!(summary.head_lines[0], "Hello, world!");
    }

    #[test]
    fn test_process_multiple_lines() {
        let mut guard = OutputGuard::new(OutputGuardConfig::default());

        guard.process(b"Line 1\n").ok();
        guard.process(b"Line 2\n").ok();
        guard.process(b"Line 3\n").ok();

        let summary = guard.finish();
        assert!(!summary.truncated);
        assert_eq!(summary.total_lines, 3);
        assert_eq!(summary.head_lines.len(), 3);
    }

    #[test]
    fn test_process_partial_lines() {
        let mut guard = OutputGuard::new(OutputGuardConfig::default());

        // Send partial line across chunks
        guard.process(b"Hello, ").ok();
        guard.process(b"world!\n").ok();

        let summary = guard.finish();
        assert_eq!(summary.total_lines, 1);
        assert_eq!(summary.head_lines[0], "Hello, world!");
    }

    #[test]
    fn test_process_exceeds_line_limit() {
        let dir = tempfile::TempDir::new().unwrap();
        let config = OutputGuardConfig::default()
            .with_max_lines(5)
            .with_head_lines(2)
            .with_tail_lines(2)
            .with_redirect_dir(dir.path().to_path_buf());

        let mut guard = OutputGuard::new(config);

        for i in 0..10 {
            let line = format!("Line {i}\n");
            guard.process(line.as_bytes()).ok();
        }

        assert!(guard.is_redirecting());

        let summary = guard.finish();
        assert!(summary.truncated);
        assert_eq!(summary.head_lines.len(), 2);
        assert_eq!(summary.head_lines[0], "Line 0");
        assert_eq!(summary.head_lines[1], "Line 1");
    }

    #[test]
    fn test_process_exceeds_byte_limit() {
        let dir = tempfile::TempDir::new().unwrap();
        let config = OutputGuardConfig::default()
            .with_max_bytes(50)
            .with_head_lines(2)
            .with_tail_lines(2)
            .with_redirect_dir(dir.path().to_path_buf());

        let mut guard = OutputGuard::new(config);

        // Each line is about 15 bytes, so we'll exceed 50 bytes after a few
        for i in 0..10 {
            let line = format!("Line number {i}\n");
            guard.process(line.as_bytes()).ok();
        }

        let summary = guard.finish();
        assert!(summary.truncated);
    }

    #[test]
    fn test_tail_lines_preserved() {
        let config = OutputGuardConfig::default()
            .with_max_lines(5)
            .with_head_lines(2)
            .with_tail_lines(3)
            .with_redirect_path(PathBuf::from("/tmp/test-guard-tail.log"));

        let mut guard = OutputGuard::new(config);

        for i in 0..20 {
            let line = format!("Line {i}\n");
            guard.process(line.as_bytes()).ok();
        }

        let summary = guard.finish();
        assert!(summary.truncated);
        assert_eq!(summary.tail_lines.len(), 3);
        // Should have the last 3 lines
        assert_eq!(summary.tail_lines[0], "Line 17");
        assert_eq!(summary.tail_lines[1], "Line 18");
        assert_eq!(summary.tail_lines[2], "Line 19");

        // Clean up test file
        let _ = std::fs::remove_file("/tmp/test-guard-tail.log");
    }

    #[test]
    fn test_config_builders() {
        let config = OutputGuardConfig::new()
            .with_max_lines(100)
            .with_max_bytes(1000)
            .with_head_lines(10)
            .with_tail_lines(5)
            .with_redirect_path(PathBuf::from("/tmp/test.log"));

        assert_eq!(config.max_lines, 100);
        assert_eq!(config.max_bytes, 1000);
        assert_eq!(config.head_lines, 10);
        assert_eq!(config.tail_lines, 5);
        assert_eq!(config.redirect_path, Some(PathBuf::from("/tmp/test.log")));
    }

    #[test]
    fn test_config_small() {
        let config = OutputGuardConfig::small();
        assert_eq!(config.max_lines, 100);
        assert_eq!(config.max_bytes, 10_240);
    }

    #[test]
    fn test_config_large() {
        let config = OutputGuardConfig::large();
        assert_eq!(config.max_lines, 100_000);
        assert_eq!(config.max_bytes, 10_485_760);
    }

    #[test]
    fn test_empty_output() {
        let guard = OutputGuard::new(OutputGuardConfig::default());
        let summary = guard.finish();

        assert!(!summary.truncated);
        assert_eq!(summary.total_lines, 0);
        assert!(summary.head_lines.is_empty());
    }

    #[test]
    fn test_lines_processed_tracking() {
        let mut guard = OutputGuard::new(OutputGuardConfig::default());

        guard.process(b"Line 1\n").ok();
        guard.process(b"Line 2\n").ok();
        guard.process(b"Line 3\n").ok();

        assert_eq!(guard.lines_processed(), 3);
    }

    #[test]
    fn test_bytes_processed_tracking() {
        let mut guard = OutputGuard::new(OutputGuardConfig::default());

        guard.process(b"12345").ok();
        guard.process(b"67890").ok();

        assert_eq!(guard.bytes_processed(), 10);
    }

    #[test]
    fn test_elapsed_time() {
        let guard = OutputGuard::new(OutputGuardConfig::default());
        let elapsed = guard.elapsed();

        // Should be very small, just created
        assert!(elapsed.as_millis() < 100);
    }

    #[test]
    fn test_generate_temp_path() {
        let path = generate_temp_path(Path::new("/var/tmp/guard-logs"));
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        assert_eq!(path.parent(), Some(Path::new("/var/tmp/guard-logs")));
        assert!(
            name.starts_with(&format!("output-guard-{}-", std::process::id())),
            "{name}"
        );
        assert!(name.ends_with(".log"), "{name}");
    }

    #[test]
    fn test_invalid_utf8_handling() {
        let mut guard = OutputGuard::new(OutputGuardConfig::default());

        // Invalid UTF-8 sequence
        let invalid_utf8 = [0xFF, 0xFE, b'h', b'e', b'l', b'l', b'o', b'\n'];
        let result = guard.process(&invalid_utf8);

        // Should not panic, should handle gracefully
        assert!(result.is_ok());

        let summary = guard.finish();
        // The line should exist (with replacement characters)
        assert_eq!(summary.total_lines, 1);
    }

    #[test]
    fn test_config_serialization() {
        let config = OutputGuardConfig::default()
            .with_max_lines(500)
            .with_redirect_path(PathBuf::from("/tmp/test.log"));

        let json = serde_json::to_string(&config);
        assert!(json.is_ok());

        let json_str = json.ok().unwrap_or_default();
        let deserialized: Result<OutputGuardConfig, _> = serde_json::from_str(&json_str);
        assert!(deserialized.is_ok());

        if let Ok(d) = deserialized {
            assert_eq!(d.max_lines, 500);
            assert_eq!(d.redirect_path, Some(PathBuf::from("/tmp/test.log")));
        }
    }

    #[test]
    fn test_process_after_finish_would_error() {
        // Can't actually test this since finish() consumes self,
        // but we can verify the state transitions correctly
        let mut guard = OutputGuard::new(OutputGuardConfig::default());
        guard.process(b"test\n").ok();

        // finish() consumes the guard, so we can't process more
        // This is enforced by the type system
        let _summary = guard.finish();
    }

    #[test]
    fn test_redirect_with_tempfile() {
        use tempfile::TempDir;

        let temp_dir = TempDir::new().ok();
        if let Some(dir) = temp_dir {
            let redirect_path = dir.path().join("test-output.log");

            let config = OutputGuardConfig::default()
                .with_max_lines(3)
                .with_head_lines(1)
                .with_tail_lines(1)
                .with_redirect_path(redirect_path.clone());

            let mut guard = OutputGuard::new(config);

            for i in 0..10 {
                let line = format!("Line {i}\n");
                guard.process(line.as_bytes()).ok();
            }

            let summary = guard.finish();
            assert!(summary.truncated);
            assert!(summary.redirect_path.is_some());
            assert_eq!(summary.redirect_path, Some(redirect_path.clone()));

            // Verify the redirect file was created
            assert!(redirect_path.exists());
        }
    }
}

#[cfg(test)]
mod multi_byte_tests {
    use super::*;

    /// Lines carrying multi-byte characters of every width, including one
    /// next to each newline and an empty line.
    const LINES: [&str; 5] = [
        "> issuer — under `services.isonim-web.*`",
        "中文输出",
        "😀",
        "",
        "cafe\u{301} — done",
    ];

    /// The output split into chunks at every character boundary, so a chunk
    /// may end just before or just after a newline or a multi-byte
    /// character. (A chunk ending inside a character is decoded lossily, so
    /// it is not a char-boundary concern of the line splitter.)
    fn chunkings(output: &str) -> impl Iterator<Item = (&str, &str)> {
        output.char_indices().map(|(at, _)| output.split_at(at))
    }

    #[test]
    fn split_complete_lines_keeps_multi_byte_characters_whole() {
        assert_eq!(split_complete_lines("—a\n中\n😀"), (vec!["—a", "中"], "😀"));
        assert_eq!(split_complete_lines("—\n"), (vec!["—"], ""));
        assert_eq!(split_complete_lines("\n\n"), (vec!["", ""], ""));
        assert_eq!(
            split_complete_lines("e\u{301}"),
            (Vec::<&str>::new(), "e\u{301}")
        );
    }

    #[test]
    fn buffered_head_lines_survive_every_chunk_boundary() {
        let output = format!("{}\n", LINES.join("\n"));
        for (first, second) in chunkings(&output) {
            let mut guard = OutputGuard::new(OutputGuardConfig::default().with_head_lines(10));
            assert!(guard.process(first.as_bytes()).is_ok());
            assert!(guard.process(second.as_bytes()).is_ok());
            let summary = guard.finish();
            assert_eq!(summary.head_lines, LINES, "split at {:?}", first.len());
            assert_eq!(summary.total_lines, LINES.len());
        }
    }

    #[test]
    fn redirected_tail_lines_survive_every_chunk_boundary() {
        let Ok(dir) = tempfile::tempdir() else {
            panic!("a temporary directory for the redirect file");
        };
        let output = format!("{}\n", LINES.join("\n"));
        for (first, second) in chunkings(&output) {
            let config = OutputGuardConfig::default()
                .with_max_lines(1)
                .with_head_lines(1)
                .with_tail_lines(10)
                .with_redirect_path(dir.path().join("redirected.log"));
            let mut guard = OutputGuard::new(config);
            // The first line goes to the head and trips the redirect.
            assert!(guard.process(b"head\nhead 2\n").is_ok());
            assert!(guard.is_redirecting());
            assert!(guard.process(first.as_bytes()).is_ok());
            assert!(guard.process(second.as_bytes()).is_ok());
            let summary = guard.finish();
            assert_eq!(summary.tail_lines, LINES, "split at {:?}", first.len());
        }
    }
}

/// Redirect log retention through the guard: the cap, the sweep at the start
/// of a log, and removal when the writer exits normally.
#[cfg(test)]
mod retention_tests {
    use super::*;
    use std::fs;
    use std::process::Command;
    use std::time::Duration;
    use tempfile::TempDir;

    const CAP: usize = 64 * 1024;
    const CHILD_DIR: &str = "AH_OUTPUT_GUARD_TEST_CHILD_DIR";
    const CHILD_END: &str = "AH_OUTPUT_GUARD_TEST_CHILD_END";
    const CHILD_TEST: &str = "guard::retention_tests::child_writes_a_log_then_ends";

    fn redirecting_guard(dir: &Path) -> OutputGuard {
        OutputGuard::new(guard_config(dir))
    }

    /// A config logging to `dir` that leaves the real `/tmp` alone.
    fn guard_config(dir: &Path) -> OutputGuardConfig {
        let mut config = OutputGuardConfig::small()
            .with_redirect_dir(dir.to_path_buf())
            .with_max_redirect_file_bytes(CAP);
        config.legacy_redirect_dir = None;
        config
    }

    fn flood(guard: &mut OutputGuard, bytes: usize) {
        let line = format!("{}\n", "x".repeat(99));
        for _ in 0..bytes / line.len() {
            guard.process(line.as_bytes()).unwrap();
        }
    }

    fn logs_in(dir: &Path) -> Vec<PathBuf> {
        let mut logs: Vec<PathBuf> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.to_string_lossy().contains("output-guard-"))
            .collect();
        logs.sort();
        logs
    }

    fn age(path: &Path, by: Duration) {
        let file = fs::File::options().write(true).open(path).unwrap();
        file.set_times(fs::FileTimes::new().set_modified(SystemTime::now() - by))
            .unwrap();
    }

    #[test]
    fn a_flooding_command_leaves_a_log_within_the_cap() {
        let dir = TempDir::new().unwrap();
        let mut guard = redirecting_guard(dir.path());
        flood(&mut guard, 40 * CAP);
        let summary = guard.finish();

        let on_disk: u64 = logs_in(dir.path()).iter().map(|p| fs::metadata(p).unwrap().len()).sum();
        assert!(summary.truncated);
        assert!(summary.total_bytes >= 39 * CAP);
        assert!(
            on_disk <= CAP as u64,
            "{on_disk} bytes on disk for a {CAP}-byte cap"
        );
    }

    /// arch's tmpfs `/tmp`: one long-lived session held 52 logs, 2.5 GB.
    #[test]
    fn a_long_lived_writer_keeps_its_logs_within_its_budget() {
        const BUDGET: usize = 4 * CAP;
        let dir = TempDir::new().unwrap();
        for _ in 0..12 {
            let mut guard = OutputGuard::new(
                OutputGuardConfig::small()
                    .with_redirect_dir(dir.path().to_path_buf())
                    .with_max_redirect_file_bytes(CAP)
                    .with_max_redirect_bytes_per_writer(BUDGET),
            );
            flood(&mut guard, 4 * CAP);
            let _ = guard.finish();
            // Distinct creation times, so the oldest log is well defined.
            std::thread::sleep(Duration::from_millis(2));
        }

        let logs = logs_in(dir.path());
        let on_disk: u64 = logs.iter().map(|p| fs::metadata(p).unwrap().len()).sum();
        assert!(
            on_disk <= BUDGET as u64,
            "{on_disk} bytes in {} files",
            logs.len()
        );
        assert!(logs.len() >= 2, "the newest logs stay: {logs:?}");
    }

    #[test]
    fn the_budget_spares_a_log_another_command_is_still_writing() {
        let dir = TempDir::new().unwrap();
        let config = OutputGuardConfig::small()
            .with_redirect_dir(dir.path().to_path_buf())
            .with_max_redirect_file_bytes(CAP)
            .with_max_redirect_bytes_per_writer(2 * CAP);
        let mut long_running = OutputGuard::new(config.clone());
        // Past the redirect threshold (10 KiB), short of a rotation, so the
        // log is one file.
        flood(&mut long_running, CAP / 4);
        let still_written = logs_in(dir.path());
        assert_eq!(still_written.len(), 1);

        for _ in 0..6 {
            std::thread::sleep(Duration::from_millis(2));
            let mut guard = OutputGuard::new(config.clone());
            flood(&mut guard, 2 * CAP);
            let _ = guard.finish();
        }

        assert!(
            still_written[0].exists(),
            "a log still being written was trimmed"
        );
        flood(&mut long_running, CAP);
        assert!(long_running.finish().truncated);
    }

    #[test]
    fn starting_a_log_sweeps_a_dead_writers_day_old_log() {
        let dir = TempDir::new().unwrap();
        // No process has a pid above `pid_max` (at most 2^22 on Linux).
        let dead = dir.path().join(retention::log_name(2_000_000_000, 1));
        fs::write(&dead, b"output of a writer that crashed\n").unwrap();
        age(&dead, Duration::from_secs(25 * 60 * 60));

        let mut guard = redirecting_guard(dir.path());
        flood(&mut guard, 2 * 10_240);
        assert!(guard.is_redirecting());

        assert!(!dead.exists());
        assert_eq!(
            logs_in(dir.path()).len(),
            1,
            "only this guard's own log remains"
        );
    }

    /// The child process of the exit tests below, not a test of its own: it
    /// returns at once unless they launched it.
    #[test]
    fn child_writes_a_log_then_ends() {
        let (Ok(dir), Ok(end)) = (std::env::var(CHILD_DIR), std::env::var(CHILD_END)) else {
            return;
        };
        let dir = PathBuf::from(dir);
        let mut guard = redirecting_guard(&dir);
        flood(&mut guard, 2 * 10_240);
        assert!(guard.is_redirecting());
        fs::write(dir.join("child-wrote-its-log"), b"").unwrap();
        if end == "exit" {
            std::process::exit(0);
        }
        #[cfg(unix)]
        // SAFETY: the child kills itself, as a crash would end it.
        unsafe {
            libc::kill(libc::getpid(), libc::SIGKILL);
        }
    }

    fn run_child(dir: &Path, end: &str) -> std::process::ExitStatus {
        Command::new(std::env::current_exe().unwrap())
            .args(["--exact", CHILD_TEST, "--nocapture", "--test-threads=1"])
            .env(CHILD_DIR, dir)
            .env(CHILD_END, end)
            .status()
            .unwrap()
    }

    #[test]
    fn a_writer_that_exits_normally_removes_its_log() {
        let dir = TempDir::new().unwrap();
        let status = run_child(dir.path(), "exit");

        assert!(status.success(), "{status}");
        assert!(dir.path().join("child-wrote-its-log").exists());
        assert_eq!(logs_in(dir.path()), Vec::<PathBuf>::new());
    }

    #[cfg(unix)]
    #[test]
    fn a_crashed_writers_last_log_is_kept_for_a_day_then_swept() {
        let dir = TempDir::new().unwrap();
        let status = run_child(dir.path(), "kill");

        assert!(!status.success());
        let left = logs_in(dir.path());
        assert_eq!(left.len(), 1, "the crashed writer's log stays: {left:?}");
        let log = &left[0];

        // A guard starting while the log is fresh keeps it for diagnosis.
        let mut guard = redirecting_guard(dir.path());
        flood(&mut guard, 2 * 10_240);
        drop(guard);
        assert!(log.exists());

        // Once it is a day old, the next guard to start a log removes it.
        age(log, Duration::from_secs(25 * 60 * 60));
        let mut guard = redirecting_guard(dir.path());
        flood(&mut guard, 2 * 10_240);
        assert!(!log.exists());
    }

    /// arch, 2026-12-06: a tmpfs `/tmp` with a per-user quota; 2 GB logs
    /// pushed the user over it and failed other lanes' compiles.
    #[test]
    fn logs_default_to_the_users_cache_dir_not_tmp() {
        let env = |vars: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                vars.iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| OsString::from(value))
            }
        };
        if cfg!(windows) {
            assert_eq!(
                redirect_dir_from(env(&[("LOCALAPPDATA", r"C:\Users\u\AppData\Local")])),
                Path::new(r"C:\Users\u\AppData\Local\agent-harbor\output-guard")
            );
        } else {
            assert_eq!(
                redirect_dir_from(env(&[
                    ("XDG_CACHE_HOME", "/xdg/cache"),
                    ("HOME", "/home/u")
                ])),
                Path::new("/xdg/cache/agent-harbor/output-guard")
            );
            assert_eq!(
                redirect_dir_from(env(&[("HOME", "/home/u")])),
                Path::new("/home/u/.cache/agent-harbor/output-guard")
            );
            assert_eq!(
                redirect_dir_from(env(&[("XDG_CACHE_HOME", "relative"), ("HOME", "/home/u")])),
                Path::new("/home/u/.cache/agent-harbor/output-guard"),
                "a relative XDG_CACHE_HOME is ignored, as the XDG spec says"
            );
        }
        assert_eq!(redirect_dir_from(env(&[])), std::env::temp_dir());
    }

    #[test]
    fn a_missing_log_dir_is_created_for_this_user_only() {
        let root = TempDir::new().unwrap();
        let dir = root.path().join("cache").join("agent-harbor").join("output-guard");
        let mut guard = redirecting_guard(&dir);
        flood(&mut guard, 2 * 10_240);

        assert!(
            guard.is_redirecting(),
            "the guard degraded instead of logging"
        );
        assert_eq!(logs_in(&dir).len(), 1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&dir).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
        }
    }

    /// Builds before the move logged to `/tmp`; their dead writers' logs are
    /// swept from there too, not left behind.
    #[test]
    fn starting_a_log_sweeps_dead_writers_logs_from_the_old_tmp_dir() {
        let dir = TempDir::new().unwrap();
        let legacy = TempDir::new().unwrap();
        let dead = legacy.path().join(retention::log_name(2_000_000_000, 1));
        fs::write(&dead, b"output of a writer that crashed\n").unwrap();
        age(&dead, Duration::from_secs(25 * 60 * 60));
        let live = legacy.path().join(retention::log_name(std::process::id(), 1));
        fs::write(&live, b"this process's own log\n").unwrap();

        let mut config = guard_config(dir.path());
        config.legacy_redirect_dir = Some(legacy.path().to_path_buf());
        let mut guard = OutputGuard::new(config);
        flood(&mut guard, 2 * 10_240);

        assert!(guard.is_redirecting());
        assert!(!dead.exists());
        assert!(live.exists(), "a live writer's log is not swept");
        assert_eq!(
            logs_in(dir.path()).len(),
            1,
            "the new log goes to the new dir"
        );
    }
}
