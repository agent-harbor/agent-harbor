// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared helpers for the NSP9 AWS adapter tests.
//!
//! [`TestLog`] gives each test its own log file (the repository's test
//! guideline): the test writes its full trace there and prints nothing on
//! success; when the test panics, the log's path and size are printed so the
//! failure can be read without flooding the console.

#![allow(dead_code)]

pub mod aws_fakes;

use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// A per-test log file under cargo's per-crate integration-test temp dir.
pub struct TestLog {
    path: PathBuf,
    file: Mutex<File>,
}

impl TestLog {
    /// Create a fresh log for `test_name`. The name carries the process id
    /// and a nanosecond stamp, so reruns and parallel processes never share
    /// a file.
    pub fn new(test_name: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("nsp9-test-logs");
        std::fs::create_dir_all(&dir).expect("create test log dir");
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        let path = dir.join(format!("{test_name}-{}-{stamp}.log", std::process::id()));
        let file = File::create(&path).expect("create test log");
        Self {
            path,
            file: Mutex::new(file),
        }
    }

    /// Append one line.
    pub fn line(&self, text: impl AsRef<str>) {
        if let Ok(mut f) = self.file.lock() {
            let _ = writeln!(f, "{}", text.as_ref());
        }
    }

    /// The log's path.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TestLog {
    // AGENTS.md's test guideline: on failure, print the log's path and size.
    // The workspace clippy ban on eprintln! is for product code.
    #[allow(clippy::disallowed_methods)]
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            eprintln!("test log: {} ({size} bytes)", self.path.display());
        }
    }
}

/// Parse an `application/x-www-form-urlencoded` EC2 Query-API body into a
/// map. A repeated field is a malformed EC2 request and fails the test, so
/// the map loses nothing.
pub fn parse_form(body: &[u8]) -> std::collections::BTreeMap<String, String> {
    let mut out = std::collections::BTreeMap::new();
    for (k, v) in url::form_urlencoded::parse(body) {
        let previous = out.insert(k.to_string(), v.to_string());
        assert!(previous.is_none(), "form field `{k}` appears twice");
    }
    out
}

/// The requests a recording endpoint saw for one EC2 `Action`, parsed.
pub fn requests_for(
    captured: &[ah_cloud_vm::mock_http::CapturedRequest],
    action: &str,
) -> Vec<std::collections::BTreeMap<String, String>> {
    captured
        .iter()
        .map(|r| parse_form(&r.body))
        .filter(|f| f.get("Action").map(String::as_str) == Some(action))
        .collect()
}

/// The `Action` of a captured EC2 request.
pub fn action_of(req: &ah_cloud_vm::mock_http::CapturedRequest) -> String {
    parse_form(&req.body).get("Action").cloned().unwrap_or_default()
}
