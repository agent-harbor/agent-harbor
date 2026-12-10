// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The dynamic read allow-list filter
//! ([`sandbox_seccomp::FilterBuilder::block_filesystem_operations`]) enforced
//! by the kernel, not merely compiled.
//!
//! The filter's default action allows every system call it does not name, so
//! the supervisor gates a path only if every call that can open or probe the
//! path is named (specs/Sandboxing/Local-Sandboxing-on-Linux.md § 18). The test
//! builds the filter with the crate's builder and installs it on a dedicated
//! thread of this process: libseccomp loads it without
//! `SECCOMP_FILTER_FLAG_TSYNC`, so no other thread is filtered. The test takes
//! the filter's listener from `/proc/self/fd` and answers every notification
//! on it with `EACCES`, as a supervisor that denies every request would,
//! recording which system calls reached it. The filtered thread then opens and
//! probes a file through `openat` (the control), `openat2`, `statx` and
//! `faccessat2`, each through `syscall(2)`, so the C library cannot substitute
//! another call. Every probe is made on an unfiltered thread first and must
//! succeed there, so no case can pass on a kernel that refuses the call anyway
//! (`openat2` needs Linux 5.6, `faccessat2` Linux 5.8).
//!
//! Expected: `openat`, `statx` and `faccessat2` reach the supervisor and fail
//! with its `EACCES`; `openat2` fails with `ENOSYS` in the kernel without
//! reaching it, which makes its callers fall back to `openat`.
//!
//! The crate's `NotificationHandler` does not serve as the supervisor here: it
//! asks libseccomp for the listener with `seccomp_notify_fd(NULL)`, which
//! libseccomp 2.5 refuses with `EINVAL`. Its stat and access handlers are
//! covered by the unit tests in `src/notify.rs`.
//!
//! libseccomp keeps a single listener per process: a second filter with
//! notify rules loaded in the same process gets none, and the calls it
//! notifies fail with `ENOSYS`. This binary therefore installs the filter
//! once, in its only test.
//!
//! The test writes its full output to a unique log under
//! `target/test-logs/sandbox-seccomp/` and prints only the log path on
//! failure.

#![cfg(target_os = "linux")]

mod support;

use libseccomp_sys::{
    seccomp_notif, seccomp_notif_resp, seccomp_notify_receive, seccomp_notify_respond,
};
use sandbox_seccomp::{FilterBuilder, SeccompFilter};
use std::collections::BTreeSet;
use std::ffi::{CStr, CString};
use std::os::fd::RawFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;
use support::TestLog;

/// How long the test waits for the filtered thread before it fails.
const WAIT: Duration = Duration::from_secs(30);

/// How long the supervisor waits for a notification before it checks
/// whether to stop, in milliseconds.
const POLL_INTERVAL_MS: libc::c_int = 50;

/// What `/proc/self/fd/<n>` links to for a seccomp listener.
const LISTENER_LINK: &str = "anon_inode:seccomp notify";

/// A call made on the file under test.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Probe {
    /// `openat(AT_FDCWD, path, O_RDONLY)`: the call every C library uses for
    /// `open(3)`, which the filter sent to the supervisor before this change.
    Openat,
    /// `openat2(AT_FDCWD, path, &how, sizeof how)` with
    /// `how.flags = O_RDONLY`: opens the file like `openat`.
    Openat2,
    /// `statx(AT_FDCWD, path, 0, STATX_BASIC_STATS, &buf)`: reads the file's
    /// metadata like `newfstatat`; Rust's standard library and coreutils'
    /// `stat(1)` use it.
    Statx,
    /// `faccessat2(AT_FDCWD, path, R_OK, 0)`: probes the file like
    /// `faccessat`; glibc 2.33 and later implement `faccessat(3)` with it.
    Faccessat2,
}

/// The probes, in the order the filtered thread makes them.
const PROBES: [Probe; 4] = [
    Probe::Openat,
    Probe::Openat2,
    Probe::Statx,
    Probe::Faccessat2,
];

/// The outcome of a probe: the call's return value, or the errno it failed
/// with.
type CallResult = Result<libc::c_long, libc::c_int>;

/// `struct open_how` up to `OPEN_HOW_SIZE_VER0` (24 bytes), declared here
/// because the libc crate marks its own `#[non_exhaustive]`
/// (<https://man7.org/linux/man-pages/man2/openat2.2.html>).
#[repr(C)]
struct OpenHow {
    flags: u64,
    mode: u64,
    resolve: u64,
}

impl Probe {
    /// The system call the probe makes.
    fn syscall_number(self) -> libc::c_long {
        match self {
            Probe::Openat => libc::SYS_openat,
            Probe::Openat2 => libc::SYS_openat2,
            Probe::Statx => libc::SYS_statx,
            Probe::Faccessat2 => libc::SYS_faccessat2,
        }
    }

    /// Makes the call through `syscall(2)`, every argument passed as a full
    /// register, and closes any descriptor it opens.
    ///
    /// Runs on the filtered thread, so it makes no other call the filter
    /// notifies: reading `errno` and `close(2)` are not filtered.
    fn call(self, path: &CStr) -> CallResult {
        let at_fdcwd = libc::c_long::from(libc::AT_FDCWD);
        let read_only = libc::c_long::from(libc::O_RDONLY | libc::O_CLOEXEC);
        // SAFETY: every pointer passed is valid for the duration of the call:
        // `path` is a NUL-terminated string, `how` and `stat` are locals of
        // the sizes the kernel is told.
        let result = unsafe {
            match self {
                Probe::Openat => {
                    libc::syscall(libc::SYS_openat, at_fdcwd, path.as_ptr(), read_only)
                }
                Probe::Openat2 => {
                    let how = OpenHow {
                        flags: u64::try_from(read_only).expect("open flags are positive"),
                        mode: 0,
                        resolve: 0,
                    };
                    libc::syscall(
                        libc::SYS_openat2,
                        at_fdcwd,
                        path.as_ptr(),
                        &how as *const OpenHow,
                        std::mem::size_of::<OpenHow>(),
                    )
                }
                Probe::Statx => {
                    let mut stat = std::mem::MaybeUninit::<libc::statx>::zeroed();
                    libc::syscall(
                        libc::SYS_statx,
                        at_fdcwd,
                        path.as_ptr(),
                        libc::c_long::from(0),
                        libc::c_long::from(libc::STATX_BASIC_STATS),
                        stat.as_mut_ptr(),
                    )
                }
                Probe::Faccessat2 => libc::syscall(
                    libc::SYS_faccessat2,
                    at_fdcwd,
                    path.as_ptr(),
                    libc::c_long::from(libc::R_OK),
                    libc::c_long::from(0),
                ),
            }
        };
        if result < 0 {
            return Err(std::io::Error::last_os_error().raw_os_error().unwrap_or(0));
        }
        if matches!(self, Probe::Openat | Probe::Openat2) {
            // SAFETY: the call returned a descriptor this probe owns.
            unsafe { libc::close(RawFd::try_from(result).expect("descriptor fits an int")) };
        }
        Ok(result)
    }
}

/// What the filtered thread observed, and what reached the supervisor.
struct Outcome {
    /// Each probe and its outcome under the filter, in the order made.
    results: Vec<(Probe, CallResult)>,
    /// The system call numbers the supervisor answered, in order.
    answered: Vec<libc::c_long>,
}

/// The seccomp listeners open in this process.
fn seccomp_listeners() -> BTreeSet<RawFd> {
    std::fs::read_dir("/proc/self/fd")
        .expect("list /proc/self/fd")
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let fd = entry.file_name().to_str()?.parse::<RawFd>().ok()?;
            let target = std::fs::read_link(entry.path()).ok()?;
            (target.as_os_str() == LISTENER_LINK).then_some(fd)
        })
        .collect()
}

/// Answers every notification on `listener` with `EACCES` until `stop` is
/// set or no filtered task is left (the listener then reports `POLLHUP`), and
/// returns the system call numbers it answered, in order.
fn deny_every_request(listener: RawFd, stop: &AtomicBool) -> Vec<libc::c_long> {
    let mut answered = Vec::new();
    while !stop.load(Ordering::Acquire) {
        let mut pollfd = libc::pollfd {
            fd: listener,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one valid `pollfd`.
        let ready = unsafe { libc::poll(&mut pollfd, 1, POLL_INTERVAL_MS) };
        if ready <= 0 {
            continue; // Timed out (or interrupted): check `stop` again.
        }
        if pollfd.revents & libc::POLLIN == 0 {
            break; // POLLHUP: the filtered thread is gone.
        }
        // SAFETY: an all-zero `seccomp_notif` is valid, and the kernel
        // requires the buffer it fills to be zeroed.
        let mut request: seccomp_notif = unsafe { std::mem::zeroed() };
        // SAFETY: `request` is a valid, writable `seccomp_notif`.
        if unsafe { seccomp_notify_receive(listener, &mut request) } != 0 {
            continue; // The caller went away before we read the request.
        }
        answered.push(libc::c_long::from(request.data.nr));
        let mut response = seccomp_notif_resp {
            id: request.id,
            val: 0,
            error: -libc::EACCES,
            flags: 0,
        };
        // SAFETY: `response` is a valid `seccomp_notif_resp`. A failure means
        // the caller went away; the test then sees its missing result.
        unsafe { seccomp_notify_respond(listener, &mut response) };
    }
    answered
}

/// Builds the dynamic filter's rules and installs them on the calling thread
/// only.
fn install_dynamic_filter() -> sandbox_seccomp::Result<SeccompFilter> {
    let mut builder = FilterBuilder::new();
    builder.block_filesystem_operations()?;
    let filter = builder.build()?;
    filter.install()?;
    Ok(filter)
}

/// Installs the dynamic filter on a new thread, makes every probe there on
/// `path` while a supervisor denies every request, and returns what happened.
fn run_probes_under_dynamic_filter(path: &CStr, log: &mut TestLog) -> Outcome {
    let listeners_before = seccomp_listeners();
    let (installed_tx, installed_rx) = mpsc::channel::<Result<(), String>>();
    let (start_tx, start_rx) = mpsc::channel::<()>();
    let (results_tx, results_rx) = mpsc::channel::<Vec<(Probe, CallResult)>>();
    let path = path.to_owned();
    let filtered = std::thread::spawn(move || {
        let filter = match install_dynamic_filter() {
            Ok(filter) => filter,
            Err(error) => {
                let _ = installed_tx.send(Err(error.to_string()));
                return;
            }
        };
        let _ = installed_tx.send(Ok(()));
        // From here on this thread is filtered. It waits on a channel and
        // makes the probes; neither waiting nor sending is a call the filter
        // notifies.
        if start_rx.recv().is_err() {
            return;
        }
        let results = PROBES.iter().map(|probe| (*probe, probe.call(&path))).collect();
        let _ = results_tx.send(results);
        drop(filter);
    });

    let installed = installed_rx.recv_timeout(WAIT).unwrap_or_else(|_| {
        panic!(
            "the filtered thread did not report its install; {}",
            log.hint()
        )
    });
    if let Err(error) = installed {
        log.note(format!("installing the dynamic filter failed: {error}"));
        panic!(
            "installing the dynamic filter failed ({error}): seccomp user notification is \
             required for this test; {}",
            log.hint()
        );
    }
    let new_listeners: Vec<RawFd> =
        seccomp_listeners().difference(&listeners_before).copied().collect();
    log.note(format!(
        "listeners created by the install: {new_listeners:?}"
    ));
    let [listener] = new_listeners[..] else {
        panic!(
            "the install created {} seccomp listeners, expected exactly one; {}",
            new_listeners.len(),
            log.hint()
        );
    };

    let stop = Arc::new(AtomicBool::new(false));
    let supervisor = {
        let stop = Arc::clone(&stop);
        std::thread::spawn(move || deny_every_request(listener, &stop))
    };
    start_tx.send(()).expect("start the probes on the filtered thread");
    let results = results_rx.recv_timeout(WAIT);
    // Once it has reported, the filtered thread only drops the filter and
    // exits. It is joined while the supervisor still answers, so a notified
    // call on its way out shows up in `answered` instead of blocking the join
    // forever. A filtered thread that did not report may still be blocked in
    // a call; it is not joined then, and the assertion below names the log.
    let filtered_exit = if results.is_ok() {
        Some(filtered.join())
    } else {
        None
    };
    stop.store(true, Ordering::Release);
    let answered = supervisor.join().expect("the supervisor thread panicked");
    log.note(format!("the supervisor answered: {answered:?}"));
    let results = results.unwrap_or_else(|_| {
        panic!(
            "the filtered thread did not report within {WAIT:?}; {}",
            log.hint()
        )
    });
    if matches!(filtered_exit, Some(Err(_))) {
        panic!("the filtered thread panicked; {}", log.hint());
    }
    log.note(format!("under the filter: {results:?}"));
    Outcome { results, answered }
}

/// Describes a probe outcome for an assertion message.
fn describe(result: CallResult) -> String {
    match result {
        Ok(value) => format!("succeeded ({value})"),
        Err(errno) => format!("failed with {}", std::io::Error::from_raw_os_error(errno)),
    }
}

/// `openat2`, `statx` and `faccessat2` reach a file the way `openat`,
/// `newfstatat` and `faccessat` do. Under the dynamic filter none of them may
/// reach it unasked: `statx` and `faccessat2` go to the supervisor like their
/// older forms, and `openat2` fails with `ENOSYS`, so callers fall back to the
/// `openat` the supervisor gates. Issue:
/// 2026-12-10-the-dynamic-mode-seccomp-notify-filter-does-not-intercept-openat2-statx-or-faccessat2-so-its-read-gate-can-be-bypassed.
#[test]
fn dynamic_filter_refuses_openat2_statx_and_faccessat2_like_openat() {
    let mut log = TestLog::new("dynamic_filter_refuses_openat2_statx_and_faccessat2_like_openat");
    let directory = tempfile::tempdir().expect("create a temporary directory");
    let file = directory.path().join("denied");
    std::fs::write(&file, b"read only with the supervisor's approval\n")
        .expect("write the file under test");
    let path = CString::new(file.as_os_str().as_encoded_bytes()).expect("path without NUL bytes");
    log.note(format!("file under test: {}", file.display()));

    // Without the filter the kernel serves every probe.
    for probe in PROBES {
        let result = probe.call(&path);
        log.note(format!(
            "without the filter: {probe:?} {}",
            describe(result)
        ));
        assert!(
            result.is_ok(),
            "{probe:?} {} without the filter, so this kernel cannot show the filter's effect on \
             it; {}",
            describe(result),
            log.hint()
        );
    }

    let outcome = run_probes_under_dynamic_filter(&path, &mut log);

    let expected = |probe: Probe| -> CallResult {
        match probe {
            Probe::Openat2 => Err(libc::ENOSYS),
            Probe::Openat | Probe::Statx | Probe::Faccessat2 => Err(libc::EACCES),
        }
    };
    let wrong: Vec<String> = outcome
        .results
        .iter()
        .filter(|(probe, result)| *result != expected(*probe))
        .map(|(probe, result)| {
            format!(
                "{probe:?} {}, expected {}",
                describe(*result),
                describe(expected(*probe))
            )
        })
        .collect();
    assert!(
        wrong.is_empty(),
        "under the dynamic filter: {}; {}",
        wrong.join("; "),
        log.hint()
    );

    let supervised: Vec<libc::c_long> = PROBES
        .iter()
        .filter(|probe| expected(**probe) == Err(libc::EACCES))
        .map(|probe| probe.syscall_number())
        .collect();
    assert_eq!(
        outcome.answered,
        supervised,
        "the supervisor must see openat, statx and faccessat2 once each, in that order, and \
         never openat2; {}",
        log.hint()
    );
}
