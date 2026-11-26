// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Runs the fixture scrubber's own self-test (`scripts/scrub-cloud-fixture.py
//! --self-test`; spec § Test fixtures), so the scrubber's rules, including
//! its refusal check, are exercised with the crate's tests.
//!
//! # Mocks
//!
//! None: the real script runs under the dev shell's `python3`, isolated
//! (`-I`), on an embedded sample. Its output goes to a log file whose path is
//! printed and kept on failure.

use std::path::Path;
use std::process::{Command, Stdio};

#[test]
fn scrubber_self_test() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let script = root.join("scripts/scrub-cloud-fixture.py");
    assert!(script.is_file(), "missing {}", script.display());
    let logs = tempfile::Builder::new()
        .prefix("ah-claude-cloud-scrubber-")
        .tempdir()
        .expect("log dir");
    let log_path = logs.path().join("scrubber-self-test.log");
    let log = std::fs::File::create(&log_path).expect("log file");
    let status = Command::new("python3")
        .arg("-I")
        .arg(&script)
        .arg("--self-test")
        .current_dir(logs.path())
        .stdin(Stdio::null())
        .stdout(log.try_clone().expect("log handle"))
        .stderr(log)
        .status()
        .expect("python3 must be on PATH (it is in the dev shell)");
    let size = std::fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0);
    if !status.success() {
        // Keep the log for the developer; a passing run removes it.
        let _ = logs.keep();
    }
    assert!(
        status.success(),
        "scrubber self-test failed ({status}); log: {} ({size} bytes)",
        log_path.display()
    );
}
