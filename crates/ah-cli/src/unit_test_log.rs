// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unique per-test logs for unit tests that adopt the AGENTS.md "Test writing
//! guidelines" shape: the full output goes to
//! `target/test-logs/ah-cli/unit/<test>-<pid>-<nanos>.log`; a passing test
//! prints nothing; a failing one panics with only the log path and size.
//! Bodies return `Result<(), String>` so the failure detail lands in the log.

use std::fs::File;
use std::io::Write;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

/// One test's log.
pub(crate) struct UnitLog {
    path: PathBuf,
    file: File,
}

impl UnitLog {
    fn create(name: &str) -> Self {
        let directory =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-logs/ah-cli/unit");
        std::fs::create_dir_all(&directory).expect("create test log directory");
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let path = directory.join(format!("{name}-{}-{stamp}.log", std::process::id()));
        let file = File::options()
            .write(true)
            .create_new(true)
            .open(&path)
            .expect("create unique test log");
        Self { path, file }
    }

    /// Append one line.
    pub(crate) fn line(&mut self, text: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", text.as_ref());
    }

    /// `Err(message)` unless `held`, logging the check either way.
    pub(crate) fn ensure(&mut self, held: bool, message: impl AsRef<str>) -> Result<(), String> {
        let message = message.as_ref();
        self.line(format!("{} {message}", if held { "ok" } else { "FAIL" }));
        if held {
            Ok(())
        } else {
            Err(message.to_owned())
        }
    }
}

/// Run a unit-test body with a unique log.
pub(crate) fn logged(name: &str, body: impl FnOnce(&mut UnitLog) -> Result<(), String>) {
    let mut log = UnitLog::create(name);
    log.line(format!("test: {name}"));
    match body(&mut log) {
        Ok(()) => log.line("result: ok"),
        Err(message) => {
            log.line(format!("FAILED: {message}"));
            let size = std::fs::metadata(&log.path).map_or(0, |m| m.len());
            panic!("full log: {} ({size} bytes)", log.path.display());
        }
    }
}
