// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Per-test log files (AGENTS.md "Test writing guidelines": every test writes
//! a unique log; a failure names its path and size instead of dumping it).

// Each integration-test binary compiles this module and uses a different
// subset of it.
#![allow(dead_code)]

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub fn repository_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("canonical repository root")
}

/// A test's unique log file.
pub struct TestLog {
    path: PathBuf,
}

impl TestLog {
    pub fn new(test_name: &str) -> Self {
        let root = repository_root().join("target/test-logs/ah-recovery-capability");
        fs::create_dir_all(&root).expect("create test log root");
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let path = root.join(format!("{test_name}-{}-{nonce}.log", std::process::id()));
        fs::write(&path, format!("test={test_name}\n")).expect("create test log");
        Self { path }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn line(&self, text: impl AsRef<str>) {
        let mut file = fs::OpenOptions::new().append(true).open(&self.path).expect("open test log");
        writeln!(file, "{}", text.as_ref()).expect("append test log");
    }

    /// Fail the test when `failures` is non-empty: every failure goes to the
    /// log, and the panic names the log and its size.
    pub fn finish(&self, failures: &[String]) {
        for failure in failures {
            self.line(format!("FAIL: {failure}"));
        }
        if failures.is_empty() {
            self.line("status=passed");
            return;
        }
        self.line("status=failed");
        let size = fs::metadata(&self.path).map(|meta| meta.len()).unwrap_or(0);
        panic!(
            "{} failure(s); first: {}\nlog: {} ({size} bytes)",
            failures.len(),
            failures[0],
            self.path.display()
        );
    }
}
