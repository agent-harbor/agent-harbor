// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS13 Linux verification: the broker's refusal cases, strong and real.
//!
//! `test_linux_broker_refuses_non_store_executable` drives the real
//! [`Broker`](ah_key_custody::linux::Broker) with three client processes of
//! the one probe binary:
//!
//! 1. the pinned, root-owned `/nix/store` probe is **served**;
//! 2. a user-writable copy of it is **refused** `not-pinned`;
//! 3. an instance of the pinned probe that a tracer has attached to is
//!    **refused** `traced` — a `ptrace`d process is under another process's
//!    control, so even a pinned executable is not trusted while it is traced.
//!
//! The tracer is the test process itself, which is the probe's parent, so the
//! attach is permitted under Yama `ptrace_scope` 1 (an ancestor may trace its
//! descendant) without any privilege. The probe pauses after connecting
//! (`request-on-stdin`) so the attach lands before it sends its request and
//! the broker sees `TracerPid != 0` when it snapshots the peer.
//!
//! Nothing is mocked; see `tests/support/mod.rs`.

#![cfg(target_os = "linux")]

mod support;

use std::io::{BufRead as _, BufReader, Write as _};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use support::{TestBroker, TestLog, pinned_probe, short_tempdir, user_writable_copy};

const CHALLENGE: &str = "5344533133"; // "SDS13"

#[test]
fn test_linux_broker_refuses_non_store_executable() {
    let mut log = TestLog::new("test_linux_broker_refuses_non_store_executable");
    let pinned = pinned_probe();
    log.record(format!("pinned probe at {}", pinned.display()));
    let socket_owner = short_tempdir();
    // Three connections: served, user-writable copy, ptrace-attached.
    let broker = TestBroker::start(std::slice::from_ref(&pinned), 3);
    let socket = broker.socket.to_str().expect("socket path").to_string();

    // (1) The pinned store executable is served.
    let served = support::run_probe(
        &mut log,
        &pinned,
        &["request", &socket, CHALLENGE],
        &[],
        b"",
    )
    .unwrap_or_else(|error| panic!("the pinned probe was refused: {error} {}", log.context()));
    assert!(
        served.starts_with("SERVED "),
        "the pinned probe was not served: {served:?} {}",
        log.context()
    );

    // (2) A user-writable copy is refused not-pinned.
    let copy = user_writable_copy(socket_owner.path());
    log.record(format!("user-writable copy at {}", copy.display()));
    let refused_copy =
        support::run_probe(&mut log, &copy, &["request", &socket, CHALLENGE], &[], b"")
            .expect("the copy's request completes with a refusal line");
    assert!(
        refused_copy.starts_with("REFUSED not-pinned"),
        "a non-store copy was not refused not-pinned: {refused_copy:?} {}",
        log.context()
    );

    // (3) A ptrace-attached instance of the pinned probe is refused traced.
    let refused_traced = traced_pinned_probe_request(&mut log, &pinned, &socket);
    assert!(
        refused_traced.starts_with("REFUSED traced"),
        "a ptrace-attached pinned probe was not refused traced: {refused_traced:?} {}",
        log.context()
    );

    let outcomes = broker.finish();
    log.record(format!("broker outcomes: {outcomes:?}"));
    assert_eq!(
        outcomes.len(),
        3,
        "the broker handled {} requests, not 3 {}",
        outcomes.len(),
        log.context()
    );
}

/// Start the pinned probe paused after it connects, `PTRACE_SEIZE` it from this
/// (parent) process, then let it send its request. Returns the response line
/// the broker produced while the probe was traced.
fn traced_pinned_probe_request(
    log: &mut TestLog,
    pinned: &std::path::Path,
    socket: &str,
) -> String {
    let mut child = Command::new(pinned)
        .args(["request-on-stdin", socket, CHALLENGE])
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn the pinned probe");
    let pid = child.id() as libc::pid_t;

    let mut stdin = child.stdin.take().expect("probe stdin");
    let mut stdout = BufReader::new(child.stdout.take().expect("probe stdout"));

    // Wait for the probe to connect and greet before attaching, so the tracer
    // is in place before it sends the request.
    let mut ready = String::new();
    stdout.read_line(&mut ready).expect("read CONNECTED from the probe");
    assert_eq!(
        ready.trim(),
        "CONNECTED",
        "the probe did not report CONNECTED: {ready:?} {}",
        log.context()
    );

    // PTRACE_SEIZE attaches without stopping the tracee, so it keeps running
    // and can issue its request while TracerPid names this process. An ancestor
    // is permitted by Yama ptrace_scope 1.
    // SAFETY: a ptrace request on this process's own direct child.
    let rc = unsafe {
        libc::ptrace(
            libc::PTRACE_SEIZE,
            pid,
            std::ptr::null_mut::<libc::c_void>(),
            std::ptr::null_mut::<libc::c_void>(),
        )
    };
    assert_eq!(
        rc,
        0,
        "PTRACE_SEIZE of the probe (pid {pid}) failed: {} (Yama ptrace_scope must allow an ancestor) {}",
        std::io::Error::last_os_error(),
        log.context()
    );
    log.record(format!(
        "seized pid {pid}; this tracer is pid {}",
        std::process::id()
    ));

    // Release the probe: it now sends its MAC request while traced.
    stdin.write_all(b"go\n").expect("release the probe");
    stdin.flush().expect("flush the probe stdin");
    drop(stdin);

    let mut response = String::new();
    let deadline = Instant::now() + Duration::from_secs(20);
    while response.trim().is_empty() && Instant::now() < deadline {
        response.clear();
        if stdout.read_line(&mut response).expect("read the probe response") == 0 {
            break;
        }
    }
    let line = response.trim().to_string();
    log.record(format!("traced probe response: {line:?}"));

    // The traced probe exits on its own after printing. Reap it with a loop
    // that continues past any ptrace-stop event (a tracer's `waitpid` reports a
    // traced child's stops even without `WUNTRACED`), so a stop on the way out
    // cannot leave a zombie. We do not `PTRACE_DETACH`: a SEIZEd, non-stopped
    // tracee cannot be detached and the trace ends when it exits. `Child` drop
    // on Unix neither waits nor kills, so reaping by pid here is sufficient.
    let exit = reap_tracee(pid);
    log.record(format!("traced probe exit status word: {exit:#x}"));
    drop(child);
    line
}

/// Reap `pid`, continuing it past any ptrace-stop, until it has exited or been
/// killed; returns the raw wait status word.
fn reap_tracee(pid: libc::pid_t) -> libc::c_int {
    loop {
        let mut status: libc::c_int = 0;
        // SAFETY: a blocking wait for this tracee.
        let rc = unsafe { libc::waitpid(pid, &mut status, 0) };
        if rc < 0 {
            return status;
        }
        if libc::WIFEXITED(status) || libc::WIFSIGNALED(status) {
            return status;
        }
        if libc::WIFSTOPPED(status) {
            // SAFETY: let the stopped tracee run to completion.
            unsafe {
                libc::ptrace(
                    libc::PTRACE_CONT,
                    pid,
                    std::ptr::null_mut::<libc::c_void>(),
                    std::ptr::null_mut::<libc::c_void>(),
                );
            }
        }
    }
}
