// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The per-test log files the crate's unit tests write (one file per test,
//! named with its size in assertion messages, so a failure points at its log
//! instead of printing it).

use std::io::Write as _;
use std::path::PathBuf;

/// Per-test log file, named (with its size) in assertion messages.
pub(crate) struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    pub(crate) fn new(test: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-command-relay-test-logs");
        std::fs::create_dir_all(&dir).expect("create the test log directory");
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0);
        let path = dir.join(format!("{test}-{}-{nanos}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("create the test log");
        Self { path, file }
    }

    pub(crate) fn line(&mut self, message: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", message.as_ref());
    }
}

impl std::fmt::Display for TestLog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let size = std::fs::metadata(&self.path).map(|meta| meta.len()).unwrap_or(0);
        write!(f, "log={} ({size} bytes)", self.path.display())
    }
}
