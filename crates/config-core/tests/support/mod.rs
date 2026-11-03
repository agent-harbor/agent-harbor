// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unique per-test logs for `config-core`'s pin tests (AGENTS.md "Test writing
//! guidelines"): the full output goes to
//! `target/test-logs/config-core/<test>-<pid>-<nanos>.log`; a passing test
//! prints nothing; a failing one panics with only the log path and size.
//! Bodies return `Result<(), String>` so the failure detail lands in the log.

#![allow(dead_code)]

use std::fs::File;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

/// One test's log.
pub struct TestLog {
    path: PathBuf,
    file: Mutex<File>,
}

impl TestLog {
    fn create(name: &str) -> Self {
        let directory =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-logs/config-core");
        std::fs::create_dir_all(&directory).expect("create test log directory");
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let path = directory.join(format!("{name}-{}-{stamp}.log", std::process::id()));
        let file = File::options()
            .write(true)
            .create_new(true)
            .open(&path)
            .expect("create unique test log");
        Self {
            path,
            file: Mutex::new(file),
        }
    }

    /// Append one line.
    pub fn line(&self, text: impl AsRef<str>) {
        let mut file = self.file.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let _ = writeln!(file, "{}", text.as_ref());
    }
}

/// Run a test body with a unique log.
pub fn logged(name: &str, body: impl FnOnce(&TestLog) -> Result<(), String>) {
    let log = TestLog::create(name);
    log.line(format!("test: {name}"));
    match body(&log) {
        Ok(()) => log.line("result: ok"),
        Err(message) => {
            log.line(format!("FAILED: {message}"));
            let size = std::fs::metadata(&log.path).map_or(0, |m| m.len());
            panic!("full log: {} ({size} bytes)", log.path.display());
        }
    }
}

/// `Err` with a formatted message unless `condition` holds (after logging it).
#[macro_export]
macro_rules! ensure {
    ($log:expr, $condition:expr, $($message:tt)+) => {{
        let held: bool = $condition;
        let message = format!($($message)+);
        $log.line(format!("{} {}: {message}", if held { "ok" } else { "FAIL" }, stringify!($condition)));
        if !held {
            return Err(message);
        }
    }};
}

/// `Err` unless `left == right`, logging both sides.
#[macro_export]
macro_rules! ensure_eq {
    ($log:expr, $left:expr, $right:expr, $($message:tt)+) => {{
        let left = $left;
        let right = $right;
        let held = left == right;
        let message = format!("{}: left {:?}, right {:?}", format!($($message)+), left, right);
        $log.line(format!("{} {} == {}: {message}", if held { "ok" } else { "FAIL" }, stringify!($left), stringify!($right)));
        if !held {
            return Err(message);
        }
    }};
}
