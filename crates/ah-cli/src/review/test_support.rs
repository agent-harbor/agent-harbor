// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Helpers the `ah review` command modules' unit tests share: one log file per
//! test, written in full and named on failure rather than printed.

#![allow(dead_code)]

use std::ffi::OsString;
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(unix)]
pub(crate) fn mode_bits(path: &Path) -> u32 {
    fs::metadata(path).expect("metadata").permissions().mode() & 0o777
}

pub(crate) fn write_test_log(test_name: &str, contents: &str) -> PathBuf {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock should be after epoch")
        .as_nanos();
    let dir = PathBuf::from("target/test-logs/ah-cli-review");
    fs::create_dir_all(&dir).expect("create test log dir");
    let path = dir.join(format!("{test_name}-{}-{now}.log", std::process::id()));
    fs::write(&path, contents).expect("write test log");
    path
}

pub(crate) fn log_failure_hint(path: &Path) -> String {
    let size = fs::metadata(path).map(|metadata| metadata.len()).unwrap_or(0);
    format!("test log: {} ({size} bytes)", path.display())
}

pub(crate) struct TestEnvVarGuard {
    key: &'static str,
    original: Option<OsString>,
}

impl TestEnvVarGuard {
    fn set_path(key: &'static str, value: &Path) -> Self {
        let original = std::env::var_os(key);
        std::env::set_var(key, value);
        Self { key, original }
    }

    pub(crate) fn set(key: &'static str, value: &str) -> Self {
        let original = std::env::var_os(key);
        std::env::set_var(key, value);
        Self { key, original }
    }

    pub(crate) fn remove(key: &'static str) -> Self {
        let original = std::env::var_os(key);
        std::env::remove_var(key);
        Self { key, original }
    }
}

impl Drop for TestEnvVarGuard {
    fn drop(&mut self) {
        if let Some(value) = self.original.as_ref() {
            std::env::set_var(self.key, value);
        } else {
            std::env::remove_var(self.key);
        }
    }
}

/// Create a per-test log file. Successful runs stay quiet; `ReviewFailureLog`
/// prints the path and size when the test panics.
pub(crate) fn create_review_test_log(test_name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "ah-cli-review-{test_name}-{}.log",
        uuid::Uuid::new_v4()
    ));
    std::fs::write(&path, format!("starting {test_name}\n"))
        .expect("review test log should be created");
    path
}

pub(crate) struct ReviewFailureLog(pub(crate) PathBuf);

impl Drop for ReviewFailureLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            use std::io::Write as _;

            let size = std::fs::metadata(&self.0).map(|meta| meta.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({size} bytes)",
                self.0.display()
            );
        }
    }
}

pub(crate) fn append_review_test_log(path: &Path, message: &str) {
    use std::io::Write as _;

    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(path)
        .expect("review test log should remain writable");
    writeln!(file, "{message}").expect("review test log entry should be written");
}
