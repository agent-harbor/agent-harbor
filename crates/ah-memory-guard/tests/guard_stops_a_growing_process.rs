// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros for progress.
#![allow(clippy::disallowed_methods)]
#![allow(clippy::print_stderr)]
#![cfg(target_os = "linux")]

//! A process that keeps allocating is stopped by its own memory guard before
//! it grows far past its cap (specs/Process-Memory-Bounds.md, PMB-AREQ2).
//!
//! The test binary runs itself again as the child ([`CHILD_ENV`]): the child
//! starts a real guard — the real `/proc/self/status` probe, the real
//! `SIGTERM` and the real forced exit — and then allocates and touches memory
//! without end. The parent measures the child from `/proc/<pid>/status` and
//! kills it at a safety limit far above the cap, so a guard that does nothing
//! fails the test instead of exhausting the host. No mocks: the only stand-in
//! is the child's allocation loop, which plays the leaking structure.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use ah_memory_guard::{FORCED_EXIT_STATUS, MemoryGuard, ProcSelfStatus, parse_status_footprint};

/// Set in the child's environment: `graceful` or `stubborn`.
const CHILD_ENV: &str = "AH_MEMORY_GUARD_TEST_CHILD";
/// Where the graceful child reports that its `SIGTERM` handler ran.
const MARKER_ENV: &str = "AH_MEMORY_GUARD_TEST_MARKER";

const MIB: u64 = 1024 * 1024;
/// The child's cap.
const CAP: u64 = 256 * MIB;
/// How often the child's guard checks.
const INTERVAL: Duration = Duration::from_millis(50);
/// How long the stubborn child's guard waits after asking it to stop.
const GRACE: Duration = Duration::from_secs(1);
/// The child allocates this much per step…
const STEP_BYTES: usize = 4 * 1024 * 1024;
/// …every this often: ~200 MiB/s, a faster leak than any seen in the field.
const STEP_PAUSE: Duration = Duration::from_millis(20);
/// The parent kills a child that grows past this: the guard has failed.
const SAFETY_LIMIT: u64 = 2048 * MIB;
/// Or that lives this long.
const SAFETY_TIMEOUT: Duration = Duration::from_secs(60);

static TERM_RECEIVED: AtomicBool = AtomicBool::new(false);

extern "C" fn on_sigterm(_: libc::c_int) {
    TERM_RECEIVED.store(true, Ordering::SeqCst);
}

/// The child: a real guard, then a leak.
fn run_child(mode: &str) -> ! {
    // SAFETY: installs a handler that only stores to an atomic, or ignores
    // the signal; both are async-signal-safe.
    unsafe {
        if mode == "stubborn" {
            libc::signal(libc::SIGTERM, libc::SIG_IGN);
        } else {
            libc::signal(libc::SIGTERM, on_sigterm as *const () as libc::sighandler_t);
        }
    }
    tracing_subscriber::fmt().with_writer(std::io::stderr).with_ansi(false).init();
    MemoryGuard::new("test-child", CAP, INTERVAL, GRACE, Box::new(ProcSelfStatus))
        .spawn()
        .expect("start the guard");
    let mut leak: Vec<Vec<u8>> = Vec::new();
    loop {
        if TERM_RECEIVED.load(Ordering::SeqCst) {
            // The process's own shutdown path: report and exit as SIGTERM.
            let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
            let footprint = parse_status_footprint(&status).unwrap_or(0);
            if let Ok(marker) = std::env::var(MARKER_ENV) {
                let _ = std::fs::write(marker, footprint.to_string());
            }
            std::process::exit(143);
        }
        // Touch every page so the allocation is resident.
        leak.push(vec![0xA5; STEP_BYTES]);
        std::thread::sleep(STEP_PAUSE);
    }
}

fn footprint_of(pid: u32) -> Option<u64> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    parse_status_footprint(&status)
}

struct Outcome {
    status: std::process::ExitStatus,
    peak: u64,
    /// How long after the child's log first held `watch_line` it exited.
    after_line: Option<Duration>,
}

/// Run the child in `mode` and watch it until it exits or breaks a safety
/// limit (then kill it and fail).
fn run_and_watch(
    mode: &str,
    test_name: &str,
    scratch: &Path,
    log: &Path,
    watch_line: &str,
) -> Outcome {
    let log_file = std::fs::File::create(log).expect("create the child log");
    let mut child: Child = Command::new(std::env::current_exe().expect("test binary"))
        .args([test_name, "--exact", "--nocapture", "--test-threads=1"])
        .env(CHILD_ENV, mode)
        .env(MARKER_ENV, scratch.join("terminated"))
        .env("RUST_LOG", "info")
        .stdin(Stdio::null())
        .stdout(log_file.try_clone().expect("clone the log"))
        .stderr(log_file)
        .spawn()
        .expect("spawn the child");
    let started = Instant::now();
    let mut peak = 0;
    let mut line_seen: Option<Instant> = None;
    loop {
        if line_seen.is_none()
            && std::fs::read_to_string(log).is_ok_and(|text| text.contains(watch_line))
        {
            line_seen = Some(Instant::now());
        }
        if let Some(status) = child.try_wait().expect("wait for the child") {
            return Outcome {
                status,
                peak,
                after_line: line_seen.map(|at| at.elapsed()),
            };
        }
        if let Some(footprint) = footprint_of(child.id()) {
            peak = peak.max(footprint);
        }
        if peak > SAFETY_LIMIT || started.elapsed() > SAFETY_TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            panic!(
                "the {mode} child was not stopped by its guard: it reached {} MiB in {:?} \
                 with a cap of {} MiB (log: {})",
                peak / MIB,
                started.elapsed(),
                CAP / MIB,
                log.display(),
            );
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn scratch(name: &str) -> (PathBuf, PathBuf) {
    let dir = std::env::temp_dir().join(format!("ah-memory-guard-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create the scratch dir");
    let log = dir.join("child.log");
    (dir, log)
}

fn report(log: &Path) -> String {
    let size = std::fs::metadata(log).map(|m| m.len()).unwrap_or(0);
    format!("child log: {} ({size} bytes)", log.display())
}

#[test]
fn a_growing_process_is_stopped_cleanly_near_its_cap() {
    if let Ok(mode) = std::env::var(CHILD_ENV) {
        run_child(&mode);
    }
    let (dir, log) = scratch("graceful");
    let outcome = run_and_watch(
        "graceful",
        "a_growing_process_is_stopped_cleanly_near_its_cap",
        &dir,
        &log,
        "over its memory cap after shedding",
    );
    let reported: Option<u64> = std::fs::read_to_string(dir.join("terminated"))
        .ok()
        .and_then(|s| s.trim().parse().ok());
    assert_eq!(
        outcome.status.code(),
        Some(143),
        "the guard asked the process to stop and its SIGTERM path ran; {}",
        report(&log)
    );
    assert!(
        reported.is_some(),
        "the child's SIGTERM handler ran; {}",
        report(&log)
    );
    // At ~200 MiB/s and a 50 ms interval the overshoot is ~10 MiB a check;
    // allow a generous margin for a loaded host.
    let margin = 256 * MIB;
    assert!(
        outcome.peak < CAP + margin,
        "the child peaked at {} MiB, over its {} MiB cap by more than {} MiB; {}",
        outcome.peak / MIB,
        CAP / MIB,
        margin / MIB,
        report(&log)
    );
    let log_text = std::fs::read_to_string(&log).unwrap_or_default();
    let _ = std::io::stderr().flush();
    assert!(
        log_text.contains("over its memory cap"),
        "the guard logged the stop; {}",
        report(&log)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_process_that_ignores_the_stop_is_exited_after_the_grace() {
    if let Ok(mode) = std::env::var(CHILD_ENV) {
        run_child(&mode);
    }
    let (dir, log) = scratch("stubborn");
    // The child ignores SIGTERM, so the guard cannot stop it cleanly: it says
    // so when the child first goes over its cap, keeps trying, and exits the
    // child itself once the child has been over the cap for the grace period.
    let outcome = run_and_watch(
        "stubborn",
        "a_process_that_ignores_the_stop_is_exited_after_the_grace",
        &dir,
        &log,
        "cannot be stopped cleanly yet",
    );
    assert_eq!(
        outcome.status.code(),
        Some(FORCED_EXIT_STATUS),
        "the guard exited the process itself; {}",
        report(&log)
    );
    let after = outcome.after_line.expect("the guard reported that it could not stop the child");
    // The line is seen up to one parent poll (10 ms) after it was written.
    assert!(
        after + Duration::from_millis(50) >= GRACE,
        "the guard waited out the grace period after first finding the child over its cap \
         ({after:?}, grace {GRACE:?}); {}",
        report(&log)
    );
    let _ = std::fs::remove_dir_all(&dir);
}
