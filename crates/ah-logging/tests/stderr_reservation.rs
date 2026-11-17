// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! While a process's stderr is reserved for a terminal another program draws
//! on (`ah_logging::reserve_stderr`), ah-logging writes nothing there: its
//! own notices (an omitted oversized record, a failed write, dropped records)
//! and the panic hook's message wait until the reservation ends, and the
//! panic is in the log file (specs/Logging-Guidelines.md § "A terminal another
//! program draws on").
//!
//! The capture wrapper `llm-api-proxy raw-tls-mitm-launch
//! --inherit-child-stdio` shares the agent's terminal, on which the agent's
//! TUI is drawn; it reserves its stderr while the agent runs.
//!
//! Each test re-runs itself as a child that logs to a file, with its stderr
//! piped, and writes a marker to stderr just before it ends the reservation.
//! Nothing of ah-logging's may precede the marker. No mock: the child uses
//! the real file logging and the real panic hook.

use ah_process_output::ReliableOutput;
use std::path::Path;
use std::process::{Command, Output};

/// Set in the child: which scenario, and the log file it writes.
const CHILD_SCENARIO: &str = "AH_TEST_STDERR_RESERVATION_SCENARIO";
const CHILD_LOG: &str = "AH_TEST_STDERR_RESERVATION_LOG";

/// What the child writes to stderr just before it ends the reservation.
const RELEASED: &str = "STDERR-RESERVATION-RELEASED";

/// The log file's size limit in the child: small enough that one record
/// exceeds it.
const MAX_FILE_SIZE: u64 = 512;

/// The log file's size limit in the `queued` scenario: room for every queued
/// record, which one oversized record still exceeds.
const QUEUED_MAX_FILE_SIZE: u64 = 512 * 1024;

/// How many records the `queued` scenario logs just before the stop.
const QUEUED_RECORDS: usize = 2000;

fn write_stderr(text: &str) {
    use std::io::Write as _;
    let mut stderr = std::io::stderr().lock();
    let _ = writeln!(stderr, "{text}");
    let _ = stderr.flush();
}

/// Wait until `log` contains `needle`: the background writer handled the
/// record before the reservation ends.
fn wait_for_log(log: &Path, needle: &str) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while std::time::Instant::now() < deadline {
        if std::fs::read_to_string(log).is_ok_and(|text| text.contains(needle)) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

fn child(scenario: &str, log: &Path) -> ! {
    let guard = ah_logging::init_to_file_with_config(
        "stderr-reservation-test",
        ah_logging::Level::INFO,
        ah_logging::LogFormat::Plaintext,
        log,
        ah_logging::FileLoggingConfig {
            max_file_size_bytes: if scenario.starts_with("queued") {
                QUEUED_MAX_FILE_SIZE
            } else {
                MAX_FILE_SIZE
            },
            retained_files: 2,
        },
    )
    .expect("file logging");
    ah_logging::install_panic_hook();
    let reservation = ah_logging::reserve_stderr();
    match scenario {
        "oversized" => {
            tracing::info!("{}", "x".repeat(4 * MAX_FILE_SIZE as usize));
            wait_for_log(log, "oversized log record omitted");
        }
        "panic" => {
            let _ = std::thread::Builder::new()
                .name("while-the-agent-runs".to_string())
                .spawn(|| panic!("injected panic while the terminal is reserved"))
                .expect("spawn")
                .join();
            wait_for_log(log, "injected panic");
        }
        "stopped" => {
            tracing::info!("{}", "x".repeat(4 * MAX_FILE_SIZE as usize));
            wait_for_log(log, "oversized log record omitted");
            std::thread::sleep(std::time::Duration::from_millis(200));
            write_stderr(RELEASED);
            reservation.end_into_log_file();
            drop(guard);
            std::process::exit(0);
        }
        "dying" => {
            tracing::info!("{}", "x".repeat(4 * MAX_FILE_SIZE as usize));
            wait_for_log(log, "oversized log record omitted");
            std::thread::sleep(std::time::Duration::from_millis(200));
            write_stderr(RELEASED);
            ah_logging::write_kept_notices_to_log_file();
            // A signal's default action ends the process: no destructor runs,
            // the reservation never ends.
            std::process::exit(0);
        }
        "queued" => {
            for record in 0..QUEUED_RECORDS {
                tracing::info!("queued record {record}");
            }
            // Last in the queue: its notice exists only once the background
            // writer has reached the end of what was logged before the stop.
            tracing::info!("{}", "x".repeat(2 * QUEUED_MAX_FILE_SIZE as usize));
            // At once, while the background writer still has them queued.
            ah_logging::write_kept_notices_to_log_file();
            // A signal's default action ends the process: no destructor runs,
            // and what is still queued is lost.
            std::process::exit(0);
        }
        "queued-panic" => {
            for record in 0..QUEUED_RECORDS {
                tracing::info!("queued record {record}");
            }
            // At once, while the background writer still has them queued.
            let _ = std::thread::Builder::new()
                .name("while-the-agent-runs".to_string())
                .spawn(|| panic!("injected panic after queued records"))
                .expect("spawn")
                .join();
            // A release build aborts right after the panic hook: no
            // destructor runs, and what is still queued is lost.
            std::process::exit(0);
        }
        other => panic!("unknown scenario {other}"),
    }
    // Let anything written to stderr so far arrive before the marker.
    std::thread::sleep(std::time::Duration::from_millis(200));
    write_stderr(RELEASED);
    drop(reservation);
    drop(guard);
    std::process::exit(0);
}

fn run_child(test_name: &str, scenario: &str, log: &Path) -> Output {
    Command::new(std::env::current_exe().expect("test binary"))
        .args(["--exact", test_name, "--test-threads=1", "--nocapture"])
        .env(CHILD_SCENARIO, scenario)
        .env(CHILD_LOG, log)
        .env_remove("RUST_LOG")
        .reliable_output()
        .expect("the child runs")
}

fn child_if_asked() {
    if let (Some(scenario), Some(log)) = (
        std::env::var_os(CHILD_SCENARIO),
        std::env::var_os(CHILD_LOG),
    ) {
        child(&scenario.to_string_lossy(), Path::new(&log));
    }
}

/// The child's stderr before and after the marker.
fn split_at_release(output: &Output) -> (String, String) {
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let Some(at) = stderr.find(RELEASED) else {
        panic!(
            "the child never released its reservation ({}); stderr:\n{stderr}",
            output.status
        );
    };
    (
        stderr[..at].to_string(),
        stderr[at + RELEASED.len()..].to_string(),
    )
}

/// ah-logging's notice of an omitted oversized record waits for the
/// reservation to end, and is then written once.
#[test]
fn an_oversized_record_notice_waits_for_the_reserved_stderr() {
    child_if_asked();
    let dir = tempfile::tempdir().expect("temp dir");
    let log = dir.path().join("reserved.log");
    let output = run_child(
        "an_oversized_record_notice_waits_for_the_reserved_stderr",
        "oversized",
        &log,
    );
    assert!(output.status.success(), "the child succeeds: {output:?}");
    let (during, after) = split_at_release(&output);
    assert!(
        !during.contains("ah-logging"),
        "nothing of ah-logging's while stderr is reserved:\n{during}"
    );
    assert!(
        after.contains("omitted oversized log record"),
        "the notice is written once the reservation ends:\n{after}"
    );
}

/// A panic while stderr is reserved is recorded in the log file; its message
/// waits for the reservation to end, which says where the record is.
#[test]
fn a_panic_while_stderr_is_reserved_goes_to_the_log_file() {
    child_if_asked();
    let dir = tempfile::tempdir().expect("temp dir");
    let log = dir.path().join("reserved.log");
    let output = run_child(
        "a_panic_while_stderr_is_reserved_goes_to_the_log_file",
        "panic",
        &log,
    );
    assert!(output.status.success(), "the child succeeds: {output:?}");
    let (during, after) = split_at_release(&output);
    assert!(
        !during.contains("panicked") && !during.contains("injected panic"),
        "no panic message while stderr is reserved:\n{during}"
    );
    let text = std::fs::read_to_string(&log).expect("the log file exists");
    assert!(
        text.lines()
            .any(|line| line.contains("ERROR") && line.contains("injected panic")),
        "the panic is in the log file:\n{text}"
    );
    assert!(
        after.contains("panicked") && after.contains(&log.display().to_string()),
        "once the reservation ends, stderr says a thread panicked and where the record is:\n{after}"
    );
}

/// The notice of an omitted oversized record in the log file `log`, as
/// ah-logging writes the notices it kept when a stop ends the reservation.
fn log_has_kept_notice(log: &Path) -> bool {
    std::fs::read_to_string(log).is_ok_and(|text| {
        text.lines()
            .any(|line| line.contains("WARN") && line.contains("omitted oversized log record"))
    })
}

/// A reservation that a stop ends (`end_into_log_file`) writes the notices it
/// kept to the log file, not to stderr: the terminal is going away with the
/// session.
#[test]
fn a_stop_writes_the_kept_notices_to_the_log_file() {
    child_if_asked();
    let dir = tempfile::tempdir().expect("temp dir");
    let log = dir.path().join("reserved.log");
    let output = run_child(
        "a_stop_writes_the_kept_notices_to_the_log_file",
        "stopped",
        &log,
    );
    assert!(output.status.success(), "the child succeeds: {output:?}");
    let (during, after) = split_at_release(&output);
    assert!(
        !during.contains("ah-logging") && !after.contains("ah-logging"),
        "nothing of ah-logging's on stderr:\n{during}{after}"
    );
    assert!(
        log_has_kept_notice(&log),
        "the kept notice is in the log file:\n{}",
        std::fs::read_to_string(&log).unwrap_or_default()
    );
}

/// A process about to end on a stop signal, whose reservation never ends,
/// writes the notices kept so far to the log file
/// (`write_kept_notices_to_log_file`).
#[test]
fn a_process_ending_on_a_stop_writes_the_kept_notices_to_the_log_file() {
    child_if_asked();
    let dir = tempfile::tempdir().expect("temp dir");
    let log = dir.path().join("reserved.log");
    let output = run_child(
        "a_process_ending_on_a_stop_writes_the_kept_notices_to_the_log_file",
        "dying",
        &log,
    );
    assert!(output.status.success(), "the child succeeds: {output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !stderr.contains("ah-logging"),
        "nothing of ah-logging's on stderr:\n{stderr}"
    );
    assert!(
        log_has_kept_notice(&log),
        "the kept notice is in the log file:\n{}",
        std::fs::read_to_string(&log).unwrap_or_default()
    );
}

/// The background log writer's queue is flushed before the kept notices are
/// written: the records logged before the stop reach the log file, ahead of
/// the notices, even when the process ends right after, and a notice the
/// writer produces on the way (for an oversized record queued last) is among
/// the notices written.
#[test]
fn the_kept_notices_follow_the_records_queued_before_the_stop() {
    child_if_asked();
    let dir = tempfile::tempdir().expect("temp dir");
    let log = dir.path().join("reserved.log");
    let output = run_child(
        "the_kept_notices_follow_the_records_queued_before_the_stop",
        "queued",
        &log,
    );
    assert!(output.status.success(), "the child succeeds: {output:?}");
    let text = std::fs::read_to_string(&log).unwrap_or_default();
    let lines: Vec<&str> = text.lines().collect();
    let last_record = format!("queued record {}", QUEUED_RECORDS - 1);
    let last_record_at = lines.iter().position(|line| line.ends_with(&last_record));
    let notice_at = lines
        .iter()
        .position(|line| line.contains("WARN") && line.contains("omitted oversized log record"));
    let summary = format!(
        "{} lines; last queued record at {last_record_at:?}, notice at {notice_at:?}",
        lines.len()
    );
    assert!(
        last_record_at.is_some(),
        "every record queued before the stop is in the log file ({summary})"
    );
    assert!(
        notice_at.is_some_and(|notice| Some(notice) > last_record_at),
        "the kept notice follows the queued records ({summary})"
    );
}

/// A panic is recorded after the records logged before it, as the kept
/// notices are on a stop: the panic hook waits for the background writer's
/// queue first. A release build aborts right after the hook, and the records
/// still queued would otherwise land after the panic record, or not at all.
#[test]
fn the_panic_record_follows_the_records_queued_before_the_panic() {
    child_if_asked();
    let dir = tempfile::tempdir().expect("temp dir");
    let log = dir.path().join("reserved.log");
    let output = run_child(
        "the_panic_record_follows_the_records_queued_before_the_panic",
        "queued-panic",
        &log,
    );
    assert!(output.status.success(), "the child succeeds: {output:?}");
    let text = std::fs::read_to_string(&log).unwrap_or_default();
    let lines: Vec<&str> = text.lines().collect();
    let last_record = format!("queued record {}", QUEUED_RECORDS - 1);
    let last_record_at = lines.iter().position(|line| line.ends_with(&last_record));
    let panic_at = lines
        .iter()
        .position(|line| line.contains("ERROR panic") && line.contains("injected panic"));
    let summary = format!(
        "{} lines; last queued record at {last_record_at:?}, panic at {panic_at:?}",
        lines.len()
    );
    assert!(
        last_record_at.is_some(),
        "every record queued before the panic is in the log file ({summary})"
    );
    assert!(
        panic_at.is_some_and(|panic| Some(panic) > last_record_at),
        "the panic record follows the queued records ({summary})"
    );
}
