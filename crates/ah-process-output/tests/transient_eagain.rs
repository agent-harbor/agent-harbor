// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Collecting a child's output under transient resource exhaustion
//! (agent-harbor #679, #681): poll(2) and thread starts failing with EAGAIN,
//! as they do on a host short of memory, neither panic nor abort.

#![cfg(target_os = "linux")]

#[path = "support/eagain_shim.rs"]
mod eagain_shim;

use ah_process_output::{ReliableOutput, ReliableWaitWithOutput};
use std::process::{Command, Stdio};

fn sh(script: &str) -> Command {
    let mut command = Command::new("sh");
    command.args(["-c", script]);
    command
}

/// The child's half: collect output while poll fails.
#[test]
fn collects_output_under_the_shim() {
    if !eagain_shim::in_child() {
        return;
    }
    let output = sh("echo out; echo err >&2").reliable_output().expect("output");
    assert_eq!(output.stdout, b"out\n");
    assert_eq!(output.stderr, b"err\n");
    let child = sh("echo out; echo err >&2")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn");
    let output = child.reliable_wait_with_output().expect("output");
    assert_eq!(
        (output.stdout, output.stderr),
        (b"out\n".to_vec(), b"err\n".to_vec())
    );
}

/// The process does not abort (exit 134) when poll(2) fails with EAGAIN
/// while it collects a child's stdout and stderr.
#[test]
fn a_poll_eagain_while_collecting_output_does_not_abort() {
    if eagain_shim::in_child() {
        return;
    }
    // The Rust runtime's own start-up check of stdin, stdout and stderr
    // takes one poll failure; the rest would reach std's reads.
    let status = eagain_shim::run_child("collects_output_under_the_shim", 5, 0, &[]);
    assert!(
        status.success(),
        "the child failed or aborted under the EAGAIN shim: {status}"
    );
}

/// The child's half: the stderr reader's start fails a few times, then
/// succeeds.
#[test]
fn retries_a_failed_reader_start_under_the_shim() {
    if !eagain_shim::in_child() {
        return;
    }
    eagain_shim::fail_thread_starts(3);
    let output = sh("echo out; echo err >&2").reliable_output().expect("output");
    assert_eq!(
        (output.stdout, output.stderr),
        (b"out\n".to_vec(), b"err\n".to_vec())
    );
}

/// A thread start that fails with EAGAIN a few times is retried.
#[test]
fn a_reader_start_failing_a_few_times_is_retried() {
    if eagain_shim::in_child() {
        return;
    }
    let status = eagain_shim::run_child("retries_a_failed_reader_start_under_the_shim", 0, 0, &[]);
    assert!(status.success(), "{status}");
}

/// The child's half: the stderr reader never starts. `reliable_output`
/// reports it without starting the command at all. `reliable_wait_with_output`
/// gets a running command, which would otherwise block forever on a full
/// stderr pipe, and ends it.
#[test]
fn reports_a_lasting_reader_start_failure_under_the_shim() {
    if !eagain_shim::in_child() {
        return;
    }
    let dir = std::env::var("AH_EAGAIN_DIR").expect("the scratch directory");
    let marker = std::path::Path::new(&dir).join("ran");
    eagain_shim::fail_thread_starts(1_000);
    let error = sh(&format!("touch '{}'", marker.display()))
        .reliable_output()
        .expect_err("no reader thread");
    assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock);
    assert!(!marker.exists(), "the command ran without a stderr reader");

    // With one pipe there is nothing to read on a second thread, so the
    // command runs and its output is collected, as std's `output` would.
    let output = sh("echo out; echo err >&2")
        .stderr(Stdio::null())
        .reliable_output()
        .expect("output with a single pipe");
    assert_eq!(output.stdout, b"out\n");

    let child = sh("head -c 1000000 /dev/zero >&2; sleep 600")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn");
    let started = std::time::Instant::now();
    let error = child.reliable_wait_with_output().expect_err("no reader thread");
    assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock);
    assert!(started.elapsed() < std::time::Duration::from_secs(30));
}

/// A thread start that keeps failing is reported as an error, without
/// leaving the command running.
#[test]
fn a_lasting_reader_start_failure_is_reported() {
    if eagain_shim::in_child() {
        return;
    }
    let dir = tempfile::tempdir().expect("temp dir");
    let status = eagain_shim::run_child(
        "reports_a_lasting_reader_start_failure_under_the_shim",
        0,
        0,
        &[("AH_EAGAIN_DIR", dir.path().to_str().expect("utf-8 path"))],
    );
    assert!(status.success(), "{status}");
}
