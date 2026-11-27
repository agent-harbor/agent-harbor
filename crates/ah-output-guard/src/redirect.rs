// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! File redirection for excess output.
//!
//! This module provides [`FileRedirect`] which handles writing excess output
//! to a file when the output exceeds configured limits. It tracks the file path
//! and total bytes written for later reference in output summaries.
//!
//! # Design
//!
//! The file redirect is designed to:
//!
//! - Handle I/O errors gracefully without panicking
//! - Track statistics about bytes written
//! - Provide the file path for inclusion in agent summaries
//! - Optionally cap what the file keeps on disk ([`FileRedirect::create_capped`]),
//!   keeping the latest output
//!
//! # Example
//!
//! ```no_run
//! use ah_output_guard::FileRedirect;
//! use std::path::Path;
//!
//! let mut redirect = FileRedirect::create(Path::new("/tmp/output.log")).unwrap();
//! redirect.write(b"Some output data").unwrap();
//! redirect.write(b"More output data").unwrap();
//!
//! println!("Wrote {} bytes to {}", redirect.bytes_written(), redirect.path().display());
//! ```

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::retention::{ActiveLog, rotated_path};

/// Errors that can occur during file redirection.
#[derive(Debug, Error)]
pub enum RedirectError {
    /// Failed to create the output file.
    #[error("failed to create redirect file at {path}: {source}")]
    CreateFailed {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    /// Failed to write to the output file.
    #[error("failed to write to redirect file at {path}: {source}")]
    WriteFailed {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    /// Failed to flush the output file.
    #[error("failed to flush redirect file at {path}: {source}")]
    FlushFailed {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

/// Handle for writing excess output to a file.
///
/// This struct wraps a file handle and tracks metadata about the redirection,
/// including the total bytes written. It uses buffered I/O for efficiency.
///
/// # Buffering
///
/// The file is wrapped in a [`BufWriter`] for efficient I/O. The buffer is
/// flushed when the redirect is finished or dropped.
///
/// # Debug Implementation
///
/// The Debug implementation only shows the path and bytes_written fields,
/// not the internal writer state.
pub struct FileRedirect {
    /// Buffered writer for the output file.
    writer: BufWriter<File>,
    /// Path to the output file.
    path: PathBuf,
    /// Total number of bytes written so far.
    bytes_written: usize,
    /// Most bytes one part of a capped log holds; `None` when uncapped.
    part_limit: Option<usize>,
    /// Bytes in the part being written, including its rotation marker.
    part_bytes: usize,
    /// Keeps the log out of its own process's budget while it is written
    /// ([`crate::retention::trim_own_logs`]); `None` for a log outside it.
    active: Option<ActiveLog>,
}

/// The smallest part a capped log rotates at, so a rotation marker always
/// leaves room for output.
const MIN_PART_BYTES: usize = 4096;

/// The first line of every part after the first.
const ROTATION_MARKER: &str = "[output-guard: this log was capped; earlier output is in the \
     same file name with .1 appended, and anything older was discarded]\n";

impl FileRedirect {
    /// Creates a new file redirect at the specified path.
    ///
    /// The file is created if it doesn't exist, or truncated if it does.
    ///
    /// # Arguments
    ///
    /// * `path` - Path where the output file should be created.
    ///
    /// # Errors
    ///
    /// Returns [`RedirectError::CreateFailed`] if the file cannot be created.
    ///
    /// # Example
    ///
    /// ```no_run
    /// use ah_output_guard::FileRedirect;
    /// use std::path::Path;
    ///
    /// let redirect = FileRedirect::create(Path::new("/tmp/excess_output.log"))?;
    /// # Ok::<(), ah_output_guard::RedirectError>(())
    /// ```
    pub fn create(path: &Path) -> Result<Self, RedirectError> {
        let file = File::create(path).map_err(|source| RedirectError::CreateFailed {
            path: path.to_path_buf(),
            source,
        })?;

        Ok(Self {
            writer: BufWriter::new(file),
            path: path.to_path_buf(),
            bytes_written: 0,
            part_limit: None,
            part_bytes: 0,
            active: None,
        })
    }

    /// Creates a redirect whose files never hold more than `max_file_bytes`
    /// (or 8 KiB, if that is larger) on disk, keeping the latest output.
    ///
    /// The log is written in two parts of half the cap each. When the current
    /// part is full it is renamed to the log's path with `.1` appended,
    /// replacing (and so discarding) the part before it, and a new part
    /// starts at the log's path with a marker line saying so. A command that
    /// writes gigabytes therefore leaves at most `max_file_bytes`, ending
    /// with its latest output. [`bytes_written`](Self::bytes_written) still
    /// counts everything written.
    ///
    /// # Errors
    ///
    /// Returns [`RedirectError::CreateFailed`] if the file cannot be created.
    pub fn create_capped(path: &Path, max_file_bytes: usize) -> Result<Self, RedirectError> {
        let mut redirect = Self::create(path)?;
        redirect.part_limit = Some((max_file_bytes / 2).max(MIN_PART_BYTES));
        Ok(redirect)
    }

    /// Writes data to the redirect file.
    ///
    /// The data is buffered for efficiency. Call [`finish`](Self::finish) to
    /// ensure all data is flushed to disk.
    ///
    /// # Arguments
    ///
    /// * `data` - The bytes to write to the file.
    ///
    /// # Returns
    ///
    /// The number of bytes written on success.
    ///
    /// # Errors
    ///
    /// Returns [`RedirectError::WriteFailed`] if writing fails.
    ///
    /// # Example
    ///
    /// ```no_run
    /// use ah_output_guard::FileRedirect;
    /// use std::path::Path;
    ///
    /// let mut redirect = FileRedirect::create(Path::new("/tmp/output.log"))?;
    /// let written = redirect.write(b"Hello, world!\n")?;
    /// assert_eq!(written, 14);
    /// # Ok::<(), ah_output_guard::RedirectError>(())
    /// ```
    pub fn write(&mut self, data: &[u8]) -> Result<usize, RedirectError> {
        let mut rest = data;
        while !rest.is_empty() {
            let room = self
                .part_limit
                .map_or(rest.len(), |limit| limit.saturating_sub(self.part_bytes));
            if room == 0 {
                self.rotate()?;
                continue;
            }
            let (now, later) = rest.split_at(room.min(rest.len()));
            self.write_to_part(now)?;
            rest = later;
        }

        self.bytes_written = self.bytes_written.saturating_add(data.len());
        Ok(data.len())
    }

    /// Protects this log from its process's budget until the redirect is
    /// finished or dropped.
    pub(crate) fn mark_active(&mut self) {
        self.active = Some(ActiveLog::new(self.path.clone()));
    }

    fn write_to_part(&mut self, data: &[u8]) -> Result<(), RedirectError> {
        self.writer.write_all(data).map_err(|source| RedirectError::WriteFailed {
            path: self.path.clone(),
            source,
        })?;
        self.part_bytes = self.part_bytes.saturating_add(data.len());
        Ok(())
    }

    /// Moves the full part to the `.1` path and starts a new part with the
    /// rotation marker.
    fn rotate(&mut self) -> Result<(), RedirectError> {
        self.flush()?;
        std::fs::rename(&self.path, rotated_path(&self.path)).map_err(|source| {
            RedirectError::WriteFailed {
                path: self.path.clone(),
                source,
            }
        })?;
        let file = File::create(&self.path).map_err(|source| RedirectError::CreateFailed {
            path: self.path.clone(),
            source,
        })?;
        self.writer = BufWriter::new(file);
        self.part_bytes = 0;
        self.write_to_part(ROTATION_MARKER.as_bytes())
    }

    /// Writes a line of text followed by a newline.
    ///
    /// This is a convenience method for writing text lines.
    ///
    /// # Arguments
    ///
    /// * `line` - The line to write (newline will be appended).
    ///
    /// # Returns
    ///
    /// The total number of bytes written (including the newline).
    ///
    /// # Errors
    ///
    /// Returns [`RedirectError::WriteFailed`] if writing fails.
    pub fn write_line(&mut self, line: &str) -> Result<usize, RedirectError> {
        let line_bytes = self.write(line.as_bytes())?;
        let newline_bytes = self.write(b"\n")?;
        Ok(line_bytes + newline_bytes)
    }

    /// Returns the path to the redirect file.
    ///
    /// This path can be included in output summaries so agents know where
    /// to find the complete output.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Returns the total number of bytes written so far.
    ///
    /// This count includes all data written via [`write`](Self::write) and
    /// [`write_line`](Self::write_line).
    #[must_use]
    pub fn bytes_written(&self) -> usize {
        self.bytes_written
    }

    /// Flushes the internal buffer to disk.
    ///
    /// This ensures all buffered data is written to the file. It's automatically
    /// called when the redirect is dropped, but calling it explicitly allows
    /// handling any flush errors.
    ///
    /// # Errors
    ///
    /// Returns [`RedirectError::FlushFailed`] if flushing fails.
    pub fn flush(&mut self) -> Result<(), RedirectError> {
        self.writer.flush().map_err(|source| RedirectError::FlushFailed {
            path: self.path.clone(),
            source,
        })
    }

    /// Finishes writing to the redirect file and returns summary information.
    ///
    /// This method flushes the buffer and returns the file path and total bytes
    /// written. The file is closed when the returned struct is dropped.
    ///
    /// # Errors
    ///
    /// Returns [`RedirectError::FlushFailed`] if the final flush fails.
    pub fn finish(mut self) -> Result<RedirectSummary, RedirectError> {
        self.flush()?;

        Ok(RedirectSummary {
            path: self.path.clone(),
            bytes_written: self.bytes_written,
        })
    }
}

impl Drop for FileRedirect {
    fn drop(&mut self) {
        // Attempt to flush on drop, but don't panic on failure.
        // We can't return errors from drop, so we just ignore them.
        // Callers who care about errors should call finish() explicitly.
        let _ = self.writer.flush();
    }
}

impl std::fmt::Debug for FileRedirect {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FileRedirect")
            .field("path", &self.path)
            .field("bytes_written", &self.bytes_written)
            .finish_non_exhaustive()
    }
}

/// Summary information about a completed file redirect.
///
/// This struct is returned by [`FileRedirect::finish`] and contains
/// the information needed to report the redirect in output summaries.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RedirectSummary {
    /// Path to the redirect file.
    pub path: PathBuf,
    /// Total bytes written to the file.
    pub bytes_written: usize,
}

impl RedirectSummary {
    /// Formats the redirect information as a human-readable string.
    ///
    /// This is suitable for including in agent output summaries.
    #[must_use]
    pub fn format(&self) -> String {
        let size = format_bytes(self.bytes_written);
        format!("Full output written to: {} ({})", self.path.display(), size)
    }
}

/// Formats a byte count as a human-readable string.
///
/// # Examples
///
/// - 500 -> "500 B"
/// - 1024 -> "1.00 KB"
/// - 1048576 -> "1.00 MB"
#[must_use]
pub fn format_bytes(bytes: usize) -> String {
    const KB: usize = 1024;
    const MB: usize = KB * 1024;
    const GB: usize = MB * 1024;

    if bytes >= GB {
        format!("{:.2} GB", bytes as f64 / GB as f64)
    } else if bytes >= MB {
        format!("{:.2} MB", bytes as f64 / MB as f64)
    } else if bytes >= KB {
        format!("{:.2} KB", bytes as f64 / KB as f64)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn test_create_and_write() {
        let temp_dir = TempDir::new().ok();
        if let Some(dir) = temp_dir {
            let file_path = dir.path().join("test_output.txt");

            let redirect = FileRedirect::create(&file_path);
            assert!(redirect.is_ok());

            let mut redirect = redirect.ok();
            if let Some(ref mut r) = redirect {
                let written = r.write(b"Hello, world!");
                assert!(written.is_ok());
                assert_eq!(written.ok().unwrap_or(0), 13);
                assert_eq!(r.bytes_written(), 13);
            }
        }
    }

    #[test]
    fn test_write_line() {
        let temp_dir = TempDir::new().ok();
        if let Some(dir) = temp_dir {
            let file_path = dir.path().join("test_lines.txt");

            let redirect = FileRedirect::create(&file_path);
            assert!(redirect.is_ok());

            let mut redirect = redirect.ok();
            if let Some(ref mut r) = redirect {
                let written1 = r.write_line("Line 1");
                let written2 = r.write_line("Line 2");

                // Each line should include the text plus newline
                assert_eq!(written1.ok().unwrap_or(0), 7); // "Line 1" + "\n"
                assert_eq!(written2.ok().unwrap_or(0), 7); // "Line 2" + "\n"
                assert_eq!(r.bytes_written(), 14);
            }
        }
    }

    #[test]
    fn test_path() {
        let temp_dir = TempDir::new().ok();
        if let Some(dir) = temp_dir {
            let file_path = dir.path().join("test_path.txt");

            let redirect = FileRedirect::create(&file_path);
            if let Ok(r) = redirect {
                assert_eq!(r.path(), file_path);
            }
        }
    }

    #[test]
    fn test_finish() {
        let temp_dir = TempDir::new().ok();
        if let Some(dir) = temp_dir {
            let file_path = dir.path().join("test_finish.txt");

            let redirect = FileRedirect::create(&file_path);
            if let Ok(mut r) = redirect {
                let _ = r.write(b"Test content");
                let summary = r.finish();

                if let Ok(s) = summary {
                    assert_eq!(s.path, file_path);
                    assert_eq!(s.bytes_written, 12);
                }

                // Verify file was actually written
                let content = fs::read_to_string(&file_path);
                if let Ok(c) = content {
                    assert_eq!(c, "Test content");
                }
            }
        }
    }

    #[test]
    fn test_redirect_summary_format() {
        let summary = RedirectSummary {
            path: PathBuf::from("/tmp/output.log"),
            bytes_written: 1_048_576, // 1 MB
        };

        let formatted = summary.format();
        assert!(formatted.contains("/tmp/output.log"));
        assert!(formatted.contains("1.00 MB"));
    }

    #[test]
    fn test_format_bytes() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(500), "500 B");
        assert_eq!(format_bytes(1023), "1023 B");
        assert_eq!(format_bytes(1024), "1.00 KB");
        assert_eq!(format_bytes(1536), "1.50 KB");
        assert_eq!(format_bytes(1_048_576), "1.00 MB");
        assert_eq!(format_bytes(1_572_864), "1.50 MB");
        assert_eq!(format_bytes(1_073_741_824), "1.00 GB");
    }

    #[test]
    fn test_multiple_writes() {
        let temp_dir = TempDir::new().ok();
        if let Some(dir) = temp_dir {
            let file_path = dir.path().join("multi_write.txt");

            let redirect = FileRedirect::create(&file_path);
            if let Ok(mut r) = redirect {
                for i in 0..100 {
                    let result = r.write_line(&format!("Line {i}"));
                    assert!(result.is_ok());
                }

                let summary = r.finish();
                assert!(summary.is_ok());

                // Verify file content
                let content = fs::read_to_string(&file_path);
                if let Ok(c) = content {
                    let lines: Vec<_> = c.lines().collect();
                    assert_eq!(lines.len(), 100);
                    assert_eq!(lines[0], "Line 0");
                    assert_eq!(lines[99], "Line 99");
                }
            }
        }
    }

    #[test]
    fn test_create_in_nonexistent_directory() {
        let result = FileRedirect::create(Path::new("/nonexistent/directory/file.txt"));
        assert!(result.is_err());

        if let Err(e) = result {
            assert!(matches!(e, RedirectError::CreateFailed { .. }));
        }
    }

    #[test]
    fn test_flush() {
        let temp_dir = TempDir::new().ok();
        if let Some(dir) = temp_dir {
            let file_path = dir.path().join("flush_test.txt");

            let redirect = FileRedirect::create(&file_path);
            if let Ok(mut r) = redirect {
                let _ = r.write(b"Before flush");
                let flush_result = r.flush();
                assert!(flush_result.is_ok());

                // Content should be visible after flush
                let content = fs::read_to_string(&file_path);
                if let Ok(c) = content {
                    assert_eq!(c, "Before flush");
                }

                // Continue writing after flush
                let _ = r.write(b" and after");
                let _ = r.finish();

                let content = fs::read_to_string(&file_path);
                if let Ok(c) = content {
                    assert_eq!(c, "Before flush and after");
                }
            }
        }
    }

    #[test]
    fn test_bytes_written_overflow_protection() {
        let temp_dir = TempDir::new().ok();
        if let Some(dir) = temp_dir {
            let file_path = dir.path().join("overflow_test.txt");

            let redirect = FileRedirect::create(&file_path);
            if let Ok(mut r) = redirect {
                // Artificially set bytes_written to near max
                r.bytes_written = usize::MAX - 10;

                // This should use saturating_add and not overflow
                let _ = r.write(b"Some data here that exceeds remaining");

                // Should saturate at MAX, not wrap around
                assert_eq!(r.bytes_written(), usize::MAX);
            }
        }
    }

    fn on_disk(path: &Path) -> usize {
        let len = |p: &Path| fs::metadata(p).map(|m| m.len() as usize).unwrap_or(0);
        len(path) + len(&rotated_path(path))
    }

    /// The incident: a command wrote 9.3 GB into one log. Whatever is written
    /// and however it is chunked, a capped log holds at most its cap on disk
    /// and ends with the latest output.
    #[test]
    fn a_capped_log_stays_within_its_cap_and_keeps_the_latest_output() {
        const CAP: usize = 64 * 1024;
        for chunk_len in [1, 100, 4096, CAP / 2 - 1, CAP / 2, CAP / 2 + 1, 3 * CAP] {
            let dir = TempDir::new().unwrap();
            let path = dir.path().join("capped.log");
            let mut redirect = FileRedirect::create_capped(&path, CAP).unwrap();

            let mut total = 0;
            let mut counter = 0usize;
            while total < 20 * CAP {
                let chunk: Vec<u8> = (0..chunk_len)
                    .map(|_| {
                        counter += 1;
                        b'a' + (counter % 26) as u8
                    })
                    .collect();
                assert_eq!(redirect.write(&chunk).unwrap(), chunk_len);
                total += chunk_len;
                assert!(
                    on_disk(&path) <= CAP,
                    "chunk {chunk_len}: {} > {CAP}",
                    on_disk(&path)
                );
            }
            redirect.write(b"\nLAST LINE\n").unwrap();
            let summary = redirect.finish().unwrap();

            assert_eq!(summary.bytes_written, total + 11, "chunk {chunk_len}");
            assert!(on_disk(&path) <= CAP, "chunk {chunk_len}");
            let latest = fs::read_to_string(&path).unwrap();
            assert!(
                latest.starts_with("[output-guard: this log was capped"),
                "chunk {chunk_len}"
            );
            assert!(latest.ends_with("\nLAST LINE\n"), "chunk {chunk_len}");
            assert!(rotated_path(&path).exists(), "chunk {chunk_len}");
        }
    }

    #[test]
    fn a_capped_log_below_its_cap_is_one_plain_file() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("small.log");
        let mut redirect = FileRedirect::create_capped(&path, 64 * 1024).unwrap();
        redirect.write(b"just a little output\n").unwrap();
        redirect.finish().unwrap();

        assert_eq!(fs::read_to_string(&path).unwrap(), "just a little output\n");
        assert!(!rotated_path(&path).exists());
    }

    #[test]
    fn a_tiny_cap_still_leaves_room_for_output_after_the_marker() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("tiny.log");
        let mut redirect = FileRedirect::create_capped(&path, 1).unwrap();
        for _ in 0..10 {
            redirect.write(&[b'x'; 5000]).unwrap();
        }
        redirect.finish().unwrap();

        assert!(on_disk(&path) <= 2 * MIN_PART_BYTES);
        assert!(fs::read_to_string(&path).unwrap().ends_with('x'));
    }

    #[test]
    fn test_redirect_summary_serialization() {
        let summary = RedirectSummary {
            path: PathBuf::from("/tmp/test.log"),
            bytes_written: 12345,
        };

        let json = serde_json::to_string(&summary);
        assert!(json.is_ok());

        let json_str = json.ok().unwrap_or_default();
        assert!(json_str.contains("/tmp/test.log"));
        assert!(json_str.contains("12345"));

        let deserialized: Result<RedirectSummary, _> = serde_json::from_str(&json_str);
        assert!(deserialized.is_ok());

        if let Ok(d) = deserialized {
            assert_eq!(d.path, PathBuf::from("/tmp/test.log"));
            assert_eq!(d.bytes_written, 12345);
        }
    }
}
