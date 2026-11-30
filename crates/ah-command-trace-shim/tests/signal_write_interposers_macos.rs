// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The shim's signal-context work reaches no other library's hooks: not its
//! `write`, nor any other libc call.
//!
//! Spec: `specs/Command-Execution-Tracing.md` § "9. Signal-context safety".
//! Issue: `issues/2026-11-28-on-macos-the-command-trace-shims-signal-context-write-reaches-other-libraries-write-hooks-and-deadlocks-them.org`.
//!
//! dyld skips an image's own `__interpose` tuples for that image's calls, but
//! applies every *other* image's tuples to them. The shim's wait hook runs
//! inside the program's `SIGCHLD` handler (bash reaps from there) and writes
//! the reaped child's `CommandEnd` to the recorder; if a second library
//! interposes `write` (reprobuild's monitor shim does, behind a non-recursive
//! lock the interrupted code may hold), that write enters the other library's
//! hook from signal context and the thread waits on itself for ever.
//!
//! The case runs **this test binary** as the program, with
//! `DYLD_INSERT_LIBRARIES` naming the shim and `<probe>` in either order, and a
//! live recorder. `<probe>` is a small C library, compiled here, that
//! interposes `write` and counts the calls that reach it, apart for those made
//! while the helper has "armed" it. The helper is a constructor: it spawns a
//! child (this binary again, which only exits) with `SIGCHLD` blocked, lets it
//! end, then unblocks `SIGCHLD` so the handler (which reaps through the hooked
//! `waitpid`, as bash's does) runs on the helper's thread. Inside the handler
//! the helper also makes one `write` of its own to `/dev/null`, the control.
//!
//! The shim interposes `write` too, and dyld chains two interposers of one
//! function by load order, so what reaches the probe depends on the order:
//! - `shim:probe`: the program's calls reach the probe (the control is
//!   counted) and the shim's own `libc::write` reaches the real one;
//! - `probe:shim` (the shim inserted after the other library): the program's
//!   calls reach the shim's hook, which forwards them to libsystem past the
//!   probe, and the shim's own `libc::write` reaches the probe. This is the
//!   order that deadlocked with reprobuild's monitor shim.
//!
//! The probe also interposes the signal path's other libc calls, `getpid`,
//! `fstat`, `clock_gettime` and `gettimeofday`, which the shim does not
//! interpose itself, so in either order the shim's calls to them reach the
//! probe.
//!
//! The test requires, in both orders, that the probe saw some write in the
//! process (its tuple is live), that no write other than the control and none
//! of the other calls reached it while armed, and that the child's end
//! reached the recorder from the handler as well as from the child itself.
//! With only the `write` fix, the `shim:probe` order failed with
//! `getpid=2 fstat=1 clock_gettime=1` (exit 95).
//!
//! Nothing is mocked: the shim, dyld, the processes and the recorder are real.

#![cfg(target_os = "macos")]

use std::ffi::CString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use ah_command_trace_proto::{Request, command_id_for_pid};
use ah_command_trace_server::test_utils::TestServer;

/// Selects the helper.
const HELPER_ENV: &str = "AH_TEST_SIGNAL_WRITE_HELPER";
/// [`HELPER_ENV`]'s value in the child the helper spawns, which only exits.
const CHILD_MODE: &str = "child";
/// Where the helper writes what the probe counted, for the failure message.
const REPORT_ENV: &str = "AH_TEST_SIGNAL_WRITE_REPORT";

/// Exit codes for a failed precondition or a verdict.
const EXIT_SETUP_FAILED: i32 = 91;
const EXIT_NOT_REAPED: i32 = 92;
/// The probe saw no write at all: its tuple is not live in the process.
const EXIT_PROBE_NOT_LIVE: i32 = 93;
const EXIT_WRITE_LEAKED: i32 = 94;
/// A `getpid`, `fstat`, `clock_gettime` or `gettimeofday` reached the probe
/// while the handler ran.
const EXIT_CALL_LEAKED: i32 = 95;

const CASE_LIMIT: Duration = Duration::from_secs(30);

/// A library that interposes `write` and counts the calls that reach it: while
/// `probe_armed` is set, those to `probe_control_fd` and those to any other
/// descriptor apart; otherwise all together. Its own
/// call to `write` is not interposed (dyld skips an image's own tuples), as
/// reprobuild's hook forwards to the real one.
const PROBE_SOURCE: &str = r#"
#include <sys/stat.h>
#include <sys/time.h>
#include <sys/types.h>
#include <time.h>
#include <unistd.h>

volatile int probe_armed;
volatile int probe_control_fd = -1;
volatile long probe_control_hits;
volatile long probe_foreign_hits;
volatile long probe_unarmed_hits;
/* The signal path's other libc calls, counted only while armed. */
volatile long probe_getpid_hits;
volatile long probe_fstat_hits;
volatile long probe_clock_gettime_hits;
volatile long probe_gettimeofday_hits;

static ssize_t probe_write(int fd, const void *buf, size_t len) {
    if (probe_armed) {
        if (fd == probe_control_fd) probe_control_hits++;
        else probe_foreign_hits++;
    } else {
        probe_unarmed_hits++;
    }
    return write(fd, buf, len);
}

static pid_t probe_getpid(void) {
    if (probe_armed) probe_getpid_hits++;
    return getpid();
}

static int probe_fstat(int fd, struct stat *st) {
    if (probe_armed) probe_fstat_hits++;
    return fstat(fd, st);
}

static int probe_clock_gettime(clockid_t clock, struct timespec *ts) {
    if (probe_armed) probe_clock_gettime_hits++;
    return clock_gettime(clock, ts);
}

static int probe_gettimeofday(struct timeval *tv, void *tz) {
    if (probe_armed) probe_gettimeofday_hits++;
    return gettimeofday(tv, tz);
}

__attribute__((used, section("__DATA,__interpose")))
static const struct { const void *replacement; const void *replacee; } interposers[] = {
    { (const void *)probe_write, (const void *)write },
    { (const void *)probe_getpid, (const void *)getpid },
    { (const void *)probe_fstat, (const void *)fstat },
    { (const void *)probe_clock_gettime, (const void *)clock_gettime },
    { (const void *)probe_gettimeofday, (const void *)gettimeofday },
};
"#;

#[ctor::ctor]
fn signal_write_helper() {
    let Some(mode) = std::env::var_os(HELPER_ENV) else {
        return;
    };
    let code = if mode == CHILD_MODE { 0 } else { helper::run() };
    // SAFETY: ends the helper through the hooked libc `exit`, as a program's
    // `main` returning would.
    unsafe { libc::exit(code) };
}

mod helper {
    use super::*;
    use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};

    static REAPED: AtomicUsize = AtomicUsize::new(0);
    /// Address of the probe's `probe_armed`, for the handler.
    static ARMED_PTR: AtomicUsize = AtomicUsize::new(0);

    extern "C" {
        static environ: *const *mut libc::c_char;
    }

    /// The probe's exported variable `name`, or null.
    fn probe_symbol(name: &str) -> *mut i64 {
        let name = CString::new(name).unwrap();
        // SAFETY: a NUL-terminated name looked up in the global scope.
        unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) as *mut i64 }
    }

    /// bash's `waitchld`, reduced: with the probe armed, a control `write`
    /// of the helper's own, then reap every ended child through the hooked
    /// `waitpid`.
    extern "C" fn on_sigchld(_signal: libc::c_int) {
        // SAFETY: only async-signal-safe calls; errno is restored.
        unsafe {
            let errno = *libc::__error();
            let armed = ARMED_PTR.load(Ordering::Relaxed) as *mut i32;
            if !armed.is_null() {
                std::ptr::write_volatile(armed, 1);
            }
            let _ = libc::write(CONTROL_FD.load(Ordering::Relaxed), b"x".as_ptr().cast(), 1);
            let mut status = 0;
            while libc::waitpid(-1, &mut status, libc::WNOHANG) > 0 {
                REAPED.fetch_add(1, Ordering::Relaxed);
            }
            if !armed.is_null() {
                std::ptr::write_volatile(armed, 0);
            }
            *libc::__error() = errno;
        }
    }

    static CONTROL_FD: AtomicI32 = AtomicI32::new(-1);

    pub(super) fn run() -> i32 {
        let armed = probe_symbol("probe_armed");
        let control_fd = probe_symbol("probe_control_fd") as *mut i32;
        let control_hits = probe_symbol("probe_control_hits");
        let foreign_hits = probe_symbol("probe_foreign_hits");
        let unarmed_hits = probe_symbol("probe_unarmed_hits");
        let other_names = [
            "probe_getpid_hits",
            "probe_fstat_hits",
            "probe_clock_gettime_hits",
            "probe_gettimeofday_hits",
        ];
        let others = other_names.map(probe_symbol);
        if armed.is_null()
            || control_fd.is_null()
            || control_hits.is_null()
            || foreign_hits.is_null()
            || unarmed_hits.is_null()
            || others.iter().any(|hits| hits.is_null())
        {
            return EXIT_SETUP_FAILED;
        }
        ARMED_PTR.store(armed as usize, Ordering::Relaxed);
        // SAFETY: opens /dev/null, the control write's target.
        let devnull = unsafe { libc::open(c"/dev/null".as_ptr(), libc::O_WRONLY) };
        if devnull < 0 {
            return EXIT_SETUP_FAILED;
        }
        CONTROL_FD.store(devnull, Ordering::Relaxed);
        // SAFETY: the probe's exported variable.
        unsafe { std::ptr::write_volatile(control_fd, devnull) };

        // SAFETY: plain signal setup in a single-threaded process.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = on_sigchld as *const () as usize;
            action.sa_flags = libc::SA_RESTART;
            libc::sigemptyset(&mut action.sa_mask);
            if libc::sigaction(libc::SIGCHLD, &action, std::ptr::null_mut()) != 0 {
                return EXIT_SETUP_FAILED;
            }
        }
        let mut sigchld: libc::sigset_t = unsafe { std::mem::zeroed() };
        // SAFETY: initialises a local signal set; blocks SIGCHLD across the
        // spawn, as bash does.
        unsafe {
            libc::sigemptyset(&mut sigchld);
            libc::sigaddset(&mut sigchld, libc::SIGCHLD);
            libc::pthread_sigmask(libc::SIG_BLOCK, &sigchld, std::ptr::null_mut());
        }

        // This binary as the child, not a system binary: the shim treats a
        // SIP-protected image differently, and its end must be the one the
        // wait hook reports from the handler.
        let Ok(exe) = std::env::current_exe() else {
            return EXIT_SETUP_FAILED;
        };
        let Ok(path) = CString::new(std::os::unix::ffi::OsStrExt::as_bytes(exe.as_os_str())) else {
            return EXIT_SETUP_FAILED;
        };
        std::env::set_var(HELPER_ENV, CHILD_MODE);
        let argv = [path.as_ptr() as *mut libc::c_char, std::ptr::null_mut()];
        let mut pid: libc::pid_t = 0;
        // SAFETY: NUL-terminated argv and the process's own environment.
        let rc = unsafe {
            libc::posix_spawn(
                &mut pid,
                path.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                argv.as_ptr(),
                environ,
            )
        };
        if rc != 0 {
            return EXIT_SETUP_FAILED;
        }
        // Let the child end; SIGCHLD stays pending while blocked.
        std::thread::sleep(Duration::from_millis(500));

        // SAFETY: unblocking runs the pending handler before it returns.
        unsafe { libc::pthread_sigmask(libc::SIG_UNBLOCK, &sigchld, std::ptr::null_mut()) };
        if REAPED.load(Ordering::Relaxed) != 1 {
            return EXIT_NOT_REAPED;
        }
        // SAFETY: the probe's exported counters.
        let (control, foreign, unarmed) = unsafe {
            (
                std::ptr::read_volatile(control_hits),
                std::ptr::read_volatile(foreign_hits),
                std::ptr::read_volatile(unarmed_hits),
            )
        };
        let mut other_report = String::new();
        let mut other_total = 0;
        for (name, hits) in other_names.iter().zip(others) {
            // SAFETY: the probe's exported counter.
            let count = unsafe { std::ptr::read_volatile(hits) };
            other_total += count;
            let name = name.trim_start_matches("probe_").trim_end_matches("_hits");
            other_report.push_str(&format!(" {name}={count}"));
        }
        if let Some(report) = std::env::var_os(REPORT_ENV) {
            let _ = std::fs::write(
                report,
                format!(
                    "control={control} foreign={foreign} unarmed={unarmed}{other_report} \
                     child={pid}\n"
                ),
            );
        }
        if control + foreign + unarmed == 0 {
            return EXIT_PROBE_NOT_LIVE;
        }
        if foreign != 0 {
            return EXIT_WRITE_LEAKED;
        }
        if other_total != 0 {
            return EXIT_CALL_LEAKED;
        }
        0
    }
}

/// Compile [`PROBE_SOURCE`] into `dir` and return the library's path.
fn build_probe(dir: &Path) -> PathBuf {
    use ah_process_output::ReliableOutput;
    let library = dir.join("libwrite_probe.dylib");
    let source = dir.join("write_probe.c");
    std::fs::write(&source, PROBE_SOURCE).expect("write the probe's source");
    let compile = Command::new("cc")
        .args(["-dynamiclib", "-O1", "-install_name"])
        .arg(&library)
        .arg("-o")
        .arg(&library)
        .arg(&source)
        .reliable_output()
        .expect("run cc");
    assert!(
        compile.status.success(),
        "cc failed to build the write probe ({}): {}",
        compile.status,
        String::from_utf8_lossy(&compile.stderr)
    );
    library
}

/// What one run of the helper showed.
struct Run {
    status: std::process::ExitStatus,
    /// The helper's report: the probe's counts and the child's pid.
    report: String,
    stderr: String,
    /// `CommandEnd`s the recorder received for the child.
    child_ends: usize,
}

/// Run the helper with `DYLD_INSERT_LIBRARIES` naming `inserted` in order,
/// against a live recorder.
fn run_case(dir: &Path, inserted: &[&Path]) -> Run {
    let case = tempfile::Builder::new().prefix("case").tempdir_in(dir).expect("case dir");
    let socket = case.path().join("rec.sock");
    let home = case.path().join("home");
    let report = case.path().join("report");
    std::fs::create_dir_all(&home).expect("isolated home");
    assert!(
        socket.as_os_str().len() < 100,
        "socket path too long for sun_path: {}",
        socket.display()
    );

    let server = TestServer::new(&socket);
    let serving = server.clone();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("recorder runtime");
        let _ = runtime.block_on(serving.run());
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    while std::os::unix::net::UnixStream::connect(&socket).is_err() {
        assert!(Instant::now() < deadline, "the recorder never listened");
        std::thread::sleep(Duration::from_millis(10));
    }

    let insert = inserted
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join(":");
    let stderr_path = case.path().join("stderr");
    let mut child = Command::new(std::env::current_exe().expect("this test binary"))
        .env_clear()
        .env(HELPER_ENV, "parent")
        .env(REPORT_ENV, &report)
        .env("AH_CMDTRACE_SOCKET", &socket)
        .env("AH_CMDTRACE_LOG", "0")
        .env("DYLD_INSERT_LIBRARIES", &insert)
        .env("HOME", &home)
        .env("PATH", "/usr/bin:/bin")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(&stderr_path).expect("stderr file"))
        .spawn()
        .expect("spawn the helper");
    let deadline = Instant::now() + CASE_LIMIT;
    let status = loop {
        if let Some(status) = child.try_wait().expect("wait") {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!(
                "DYLD_INSERT_LIBRARIES={insert}: the helper hung for {CASE_LIMIT:?} (a deadlock \
                 in a write hook)"
            );
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let report = std::fs::read_to_string(&report).unwrap_or_default();
    let child_id = report
        .split_whitespace()
        .find_map(|field| field.strip_prefix("child="))
        .and_then(|pid| pid.parse::<u32>().ok())
        .map(command_id_for_pid);

    // The child reports its own end from its exit hook and the helper's wait
    // hook reports it from the handler: wait (bounded) for both.
    let runtime = tokio::runtime::Builder::new_current_thread().build().expect("runtime");
    let deadline = Instant::now() + Duration::from_secs(10);
    let child_ends = loop {
        let ends = runtime
            .block_on(server.get_requests())
            .into_iter()
            .filter(|request| {
                matches!(request, Request::CommandEnd(end) if Some(end.command_id) == child_id)
            })
            .count();
        if ends >= 2 || Instant::now() >= deadline {
            break ends;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    Run {
        status,
        report,
        stderr: std::fs::read_to_string(&stderr_path).unwrap_or_default(),
        child_ends,
    }
}

/// A reaping `SIGCHLD` handler under the shim, with a second library that
/// interposes `write` inserted beside it in either order: the shim's
/// `CommandEnd` write from inside the handler never enters the second
/// library's hook, and the end still reaches the recorder.
///
/// Fails before the fix in the `probe:shim` order: the shim's `libc::write`
/// from the handler is dispatched through the probe's tuple (exit 94,
/// `foreign=1` in the report).
///
/// @spec specs/Command-Execution-Tracing.md
#[test]
fn the_shims_signal_context_write_bypasses_other_librarys_write_hooks() {
    let shim = ah_safety_harness::locate_command_trace_shim().expect("the built shim");
    let dir = tempfile::Builder::new().prefix("sigwrite").tempdir().expect("temp dir");
    let probe = build_probe(dir.path());
    for order in [
        [shim.as_path(), probe.as_path()],
        [probe.as_path(), shim.as_path()],
    ] {
        let run = run_case(dir.path(), &order);
        let insert = format!("{}:{}", order[0].display(), order[1].display());
        assert_eq!(
            run.status.code(),
            Some(0),
            "DYLD_INSERT_LIBRARIES={insert}: helper status {} (91: setup failed, 92: child not \
             reaped in the handler, 93: the probe saw no write at all, 94: the shim's \
             write entered the probe's hook, 95: another of the shim's signal-path calls did); report: {:?}; stderr: {}",
            run.status,
            run.report,
            run.stderr
        );
        assert_eq!(
            run.child_ends, 2,
            "DYLD_INSERT_LIBRARIES={insert}: the recorder must get the child's CommandEnd from \
             the child and from the helper's wait hook in the handler; report: {:?}",
            run.report
        );
    }
}
