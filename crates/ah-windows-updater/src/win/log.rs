// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The helper's human-readable log, `%LOCALAPPDATA%\Agent
//! Harbor\update-logs\<UTC>-<pid>.log`. It records decisions and reasons;
//! never a header, a proxy or a credential. The file is created on the
//! first line, so a routine check leaves nothing behind, and a log that
//! cannot be written never stops the helper.

use super::files::ensure_parent_dirs;
use crate::paths::logs_root;
use crate::result::{file_stamp_utc, now_unix_seconds, rfc3339_utc};
use std::fs::{File, OpenOptions};
use std::io::Write;

/// An append-only log file, opened on first write.
pub struct Log {
    file: Option<File>,
    failed: bool,
    local_app_data: Option<String>,
    /// `update-logs`, where this log and the `msiexec` log go.
    pub dir: String,
    /// This log's path (empty when there is no log directory).
    pub path: String,
    /// The `<UTC>-<pid>` stamp shared with the `msiexec` log's name.
    pub stamp: String,
}

impl Log {
    /// A log under `%LOCALAPPDATA%\Agent Harbor\update-logs`, or one that
    /// writes nothing when `%LOCALAPPDATA%` is unknown.
    pub fn new(local_app_data: Option<&str>) -> Log {
        let stamp = format!(
            "{}-{}",
            file_stamp_utc(now_unix_seconds()),
            std::process::id()
        );
        let dir = local_app_data.map(logs_root).unwrap_or_default();
        let path = if dir.is_empty() {
            String::new()
        } else {
            format!("{dir}\\{stamp}.log")
        };
        Log {
            file: None,
            failed: false,
            local_app_data: local_app_data.map(str::to_string),
            dir,
            path,
            stamp,
        }
    }

    /// Makes sure `update-logs` exists (for the `msiexec` log too).
    pub fn ensure_dir(&self) -> Result<(), String> {
        match &self.local_app_data {
            Some(lad) => ensure_parent_dirs(lad, &self.dir),
            None => Err("%LOCALAPPDATA% is unknown".to_string()),
        }
    }

    /// Appends one line with its time.
    pub fn line(&mut self, text: &str) {
        if self.path.is_empty() || self.failed {
            return;
        }
        if self.file.is_none() {
            self.file = self
                .ensure_dir()
                .ok()
                .and_then(|_| OpenOptions::new().create(true).append(true).open(&self.path).ok());
            if self.file.is_none() {
                self.failed = true;
                return;
            }
        }
        if let Some(f) = self.file.as_mut() {
            let _ = writeln!(f, "{} {text}", rfc3339_utc(now_unix_seconds()));
        }
    }
}
