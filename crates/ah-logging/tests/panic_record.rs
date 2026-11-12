// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A panic is recorded in the process's log file before the process aborts
//! (specs/Logging-Guidelines.md § Panics).
//!
//! Release builds abort on a panic, so the standard library's panic message
//! goes only to stderr — for a viewer, the terminal it panicked over, often
//! one that is gone (a closed tmux pane). The file log is written by a
//! background thread from a queue that an abort discards, so the record must
//! be written synchronously by the panic hook itself.
//!
//! The test re-runs itself as a child that logs to a file, installs a hook
//! that records the panic and then aborts (as the release profile does), and
//! panics on a thread. No mock: the child uses the real file logging.

use ah_process_output::ReliableOutput;
use std::path::Path;

/// Set in the child; names the log file it writes.
const CHILD_LOG: &str = "AH_TEST_PANIC_RECORD_LOG";

/// The secret a panic message carries, which the record must not.
const TOKEN: &str = "ahpx_0123456789abcdefABCDEF";

fn child(log: &Path) -> ! {
    let _guard = ah_logging::init_to_file(
        "panic-record-test",
        ah_logging::Level::INFO,
        ah_logging::LogFormat::Plaintext,
        log,
        None,
    )
    .expect("file logging");
    std::panic::set_hook(Box::new(|info| {
        ah_logging::record_panic(info);
        std::process::abort();
    }));
    let _ = std::thread::Builder::new()
        .name("settle".to_string())
        .spawn(|| panic!("failed printing to stderr: refused {TOKEN}"))
        .unwrap()
        .join();
    unreachable!("the hook aborts");
}

/// The record names the panic's message (scrubbed of secrets), where it
/// happened, the thread and the process, and is in the file although the
/// process aborted without draining its log queue.
#[test]
fn a_panic_is_in_the_log_file_although_the_process_aborts() {
    if let Some(log) = std::env::var_os(CHILD_LOG) {
        child(Path::new(&log));
    }
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("viewer.log");
    // Only the unix-only abort-signal check below reads it.
    #[cfg_attr(not(unix), allow(unused_variables))]
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "a_panic_is_in_the_log_file_although_the_process_aborts",
            "--test-threads=1",
        ])
        .env(CHILD_LOG, &log)
        .reliable_output()
        .expect("the child runs");
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt as _;
        assert_eq!(
            output.status.signal(),
            Some(libc_sigabrt()),
            "the child aborted: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let text = std::fs::read_to_string(&log).expect("the log file exists");
    let record = text
        .lines()
        .find(|line| line.contains("panicked"))
        .unwrap_or_else(|| panic!("no panic record in {}:\n{text}", log.display()));
    assert!(record.contains("ERROR"), "{record}");
    assert!(
        record.contains("failed printing to stderr: refused"),
        "{record}"
    );
    let location = record.split("location=").nth(1).unwrap_or_default();
    let location = location.split_whitespace().next().unwrap_or_default();
    let parts: Vec<&str> = location.rsplitn(3, ':').collect();
    assert!(
        parts.len() == 3
            && parts[2].ends_with("panic_record.rs")
            && parts[..2].iter().all(|n| n.parse::<u32>().is_ok()),
        "the location is file:line:column: {record}"
    );
    assert!(record.contains("thread=settle"), "{record}");
    let pid = record.split("pid=").nth(1).unwrap_or_default();
    assert!(
        pid.starts_with(|c: char| c.is_ascii_digit()),
        "the process: {record}"
    );
    assert!(!record.contains(TOKEN), "a secret is scrubbed: {record}");
}

/// `SIGABRT`, 6 on Linux and macOS (this crate does not depend on `libc`).
#[cfg(unix)]
fn libc_sigabrt() -> i32 {
    6
}
