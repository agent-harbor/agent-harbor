// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The local log of sent and dropped reports
//! (`specs/Breakage-Ingestion-API.md` § Local log).
//!
//! `log.jsonl` in the state directory holds one JSON object per line:
//!
//! ```json
//! {"time":"2026-10-23T15:04:05Z","outcome":"accepted","report":{…}}
//! ```
//!
//! `report` is the exact report bytes that were sent (or would have been),
//! copied byte for byte into the line rather than re-serialized; `time` is to
//! the second (the file never leaves the host); `outcome` is `accepted`,
//! `duplicate`, `dry_run`, or the reason the report was dropped. The file is
//! capped at [`LOG_MAX_BYTES`] and rotated once (`log.jsonl.1`). It holds
//! nothing the report did not (never the token), so it is as non-sensitive
//! as the report; it is still created `0600` in the `0700` state directory.

use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use super::credential::{StateError, create_private_dir};
use crate::aggregate::{format_window_start, hour_start};

/// The log's file name.
pub const LOG_FILE: &str = "log.jsonl";

/// The rotated log's file name.
pub const LOG_ROTATED_FILE: &str = "log.jsonl.1";

/// The most bytes `log.jsonl` holds before it is rotated.
pub const LOG_MAX_BYTES: u64 = 1024 * 1024;

/// What became of a report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogOutcome {
    /// `202 { "disposition": "accepted" }`.
    Accepted,
    /// `202 { "disposition": "duplicate" }`.
    Duplicate,
    /// Built in dry-run mode and not sent.
    DryRun,
    /// Dropped from a full outbox queue.
    DroppedQueueFull,
    /// Retried for 24 hours without an answer.
    RetryExhausted,
    /// Dropped for a reason: the service's reason code (`unknown_field`,
    /// `installation_revoked`, …), the validator's at send time, or
    /// `http_<status>` for a status without one.
    Dropped(String),
}

impl LogOutcome {
    /// A dropped outcome for `reason`, which must be a reason code
    /// (`[a-z][a-z0-9_]{0,63}`); anything else, which could carry text from
    /// the network, becomes `unrecognized_reason`.
    pub fn dropped(reason: &str) -> Self {
        LogOutcome::Dropped(if is_reason_code(reason) {
            reason.to_string()
        } else {
            "unrecognized_reason".to_string()
        })
    }

    /// The `outcome` member's value.
    pub fn as_str(&self) -> &str {
        match self {
            LogOutcome::Accepted => "accepted",
            LogOutcome::Duplicate => "duplicate",
            LogOutcome::DryRun => "dry_run",
            LogOutcome::DroppedQueueFull => "dropped_queue_full",
            LogOutcome::RetryExhausted => "retry_exhausted",
            LogOutcome::Dropped(reason) => reason,
        }
    }
}

/// Whether `text` is a reason code: a lower-case letter, then up to 63 lower
/// case letters, digits or underscores.
pub(crate) fn is_reason_code(text: &str) -> bool {
    let bytes = text.as_bytes();
    (1..=64).contains(&bytes.len())
        && bytes[0].is_ascii_lowercase()
        && bytes.iter().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_')
}

/// `now_unix` as `YYYY-MM-DDTHH:MM:SSZ`, or `None` outside years 0000-9999.
fn format_second(now_unix: i64) -> Option<String> {
    let hour = hour_start(now_unix);
    let hour_text = format_window_start(hour)?;
    let within = now_unix - hour;
    Some(format!(
        "{}:{:02}:{:02}Z",
        hour_text.get(..13)?,
        within / 60,
        within % 60
    ))
}

/// The local log in a state directory.
#[derive(Debug, Clone)]
pub struct LocalLog {
    dir: PathBuf,
}

impl LocalLog {
    /// The log in `dir`.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// The current log file.
    pub fn path(&self) -> PathBuf {
        self.dir.join(LOG_FILE)
    }

    /// The rotated log file.
    pub fn rotated_path(&self) -> PathBuf {
        self.dir.join(LOG_ROTATED_FILE)
    }

    /// Append one line for `report` (the exact bytes sent) with `outcome`.
    ///
    /// The bytes must be one compact JSON value without a line break, which
    /// every serialized report is; anything else is refused rather than
    /// written, so the file stays one object per line.
    pub fn append(
        &self,
        now_unix: i64,
        outcome: &LogOutcome,
        report: &[u8],
    ) -> Result<(), StateError> {
        if report.contains(&b'\n')
            || report.contains(&b'\r')
            || serde_json::from_slice::<serde::de::IgnoredAny>(report).is_err()
        {
            return Err(StateError::Malformed);
        }
        let time = format_second(now_unix).ok_or(StateError::Malformed)?;
        let mut line = Vec::with_capacity(report.len() + 96);
        line.extend_from_slice(b"{\"time\":");
        line.extend_from_slice(json_string(&time).as_bytes());
        line.extend_from_slice(b",\"outcome\":");
        line.extend_from_slice(json_string(outcome.as_str()).as_bytes());
        line.extend_from_slice(b",\"report\":");
        line.extend_from_slice(report);
        line.extend_from_slice(b"}\n");

        create_private_dir(&self.dir)?;
        let path = self.path();
        let current = match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_file() => metadata.len(),
            Ok(_) => return Err(StateError::NotAFile),
            Err(error) if error.kind() == io::ErrorKind::NotFound => 0,
            Err(source) => {
                return Err(StateError::Io {
                    operation: "stat the local log",
                    source,
                });
            }
        };
        if current > 0 && current.saturating_add(line.len() as u64) > LOG_MAX_BYTES {
            fs::rename(&path, self.rotated_path()).map_err(|source| StateError::Io {
                operation: "rotate the local log",
                source,
            })?;
        }
        let mut options = fs::OpenOptions::new();
        options.append(true).create(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut file = options.open(&path).map_err(|source| StateError::Io {
            operation: "open the local log",
            source,
        })?;
        file.write_all(&line).map_err(|source| StateError::Io {
            operation: "append to the local log",
            source,
        })
    }

    /// Every line, oldest first (the rotated file, then the current one), for
    /// `ah breakage-reports log`.
    pub fn read_lines(&self) -> Result<Vec<String>, StateError> {
        let mut lines = Vec::new();
        for path in [self.rotated_path(), self.path()] {
            match fs::read_to_string(&path) {
                Ok(text) => lines.extend(text.lines().map(str::to_string)),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(source) => {
                    return Err(StateError::Io {
                        operation: "read the local log",
                        source,
                    });
                }
            }
        }
        Ok(lines)
    }

    /// Delete both files (`ah breakage-reports disable` without
    /// `--keep-log`). Absent files are not an error.
    pub fn delete(&self) -> Result<(), StateError> {
        for path in [self.path(), self.rotated_path()] {
            remove_if_present(&path)?;
        }
        Ok(())
    }
}

fn remove_if_present(path: &Path) -> Result<(), StateError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(StateError::Io {
            operation: "delete the local log",
            source,
        }),
    }
}

/// `text` as a JSON string literal.
fn json_string(text: &str) -> String {
    serde_json::Value::String(text.to_string()).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_are_to_the_second_and_reasons_are_codes() {
        // 2026-10-23T14:00:00Z + 1h 4m 5s
        assert_eq!(
            format_second(1_792_764_000 + 3600 + 245).as_deref(),
            Some("2026-10-23T15:04:05Z")
        );
        assert_eq!(
            LogOutcome::dropped("unknown_field").as_str(),
            "unknown_field"
        );
        assert_eq!(
            LogOutcome::dropped("Not a <code>").as_str(),
            "unrecognized_reason"
        );
        assert!(!is_reason_code(""));
        assert!(!is_reason_code(&"a".repeat(65)));
    }
}
