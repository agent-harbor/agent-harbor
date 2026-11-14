// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Regression tests for the error guidance of the local session conversion
//! commands.

use ah_process_output::ReliableOutput;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

static LOG_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn ah_bin() -> PathBuf {
    assert_cmd::cargo::cargo_bin!("ah").to_path_buf()
}

fn write_log(test_name: &str, stdout: &[u8], stderr: &[u8]) -> PathBuf {
    let n = LOG_COUNTER.fetch_add(1, Ordering::SeqCst);
    let path = std::env::temp_dir().join(format!("ah-session-cli-{test_name}-{n}.log"));
    let mut content = Vec::new();
    content.extend_from_slice(b"stdout:\n");
    content.extend_from_slice(stdout);
    content.extend_from_slice(b"\n\nstderr:\n");
    content.extend_from_slice(stderr);
    std::fs::write(&path, content).expect("test log should be written");
    path
}

fn assert_fails_with_guidance(test_name: &str, args: &[&str], expected: &[&str]) {
    let output = Command::new(ah_bin())
        .args(args)
        .reliable_output()
        .expect("ah command should run");
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    if output.status.success() || expected.iter().any(|needle| !combined.contains(needle)) {
        let log = write_log(test_name, &output.stdout, &output.stderr);
        panic!(
            "`ah {}` should fail with guidance; see {}",
            args.join(" "),
            log.display()
        );
    }
}

#[test]
fn session_export_missing_ahr_fails_with_file_error() {
    assert_fails_with_guidance(
        "export-missing-ahr",
        &[
            "session",
            "export",
            "--format",
            "codex",
            "/tmp/nonexistent-session.ahr",
        ],
        &[
            "failed to open AHR recording",
            "/tmp/nonexistent-session.ahr",
        ],
    );
}

#[test]
fn session_export_rejects_rest_recording_json_with_guidance() {
    let path = std::env::temp_dir().join(format!(
        "ah-session-cli-rest-recording-{}.json",
        LOG_COUNTER.fetch_add(1, Ordering::SeqCst)
    ));
    std::fs::write(&path, r#"{"format":"ahr-json","events":[]}"#)
        .expect("write REST recording JSON fixture");
    let path_str = path.to_string_lossy().to_string();

    assert_fails_with_guidance(
        "export-rest-json",
        &["session", "export", "--format", "codex", &path_str],
        &[
            "looks like JSON, not a binary AHR recording",
            "ah session recording --json",
        ],
    );
}

#[test]
fn session_import_missing_native_file_fails_with_file_error() {
    assert_fails_with_guidance(
        "import-missing-native",
        &["session", "import", "/tmp/nonexistent-session.jsonl"],
        &[
            "session file does not exist",
            "/tmp/nonexistent-session.jsonl",
        ],
    );
}

/// `resume-ahr` is implemented (Fleet-Session-Archive FSA7); a recording that
/// does not exist fails naming it, before anything is installed.
#[test]
fn session_resume_ahr_missing_recording_fails_naming_it() {
    assert_fails_with_guidance(
        "resume-ahr-missing",
        &[
            "session",
            "resume-ahr",
            "--agent",
            "codex",
            "--no-launch",
            "/tmp/nonexistent-session.ahr",
        ],
        &[
            "failed to open AHR recording",
            "/tmp/nonexistent-session.ahr",
        ],
    );
}
