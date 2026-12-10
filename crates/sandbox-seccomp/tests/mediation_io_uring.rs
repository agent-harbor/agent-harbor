// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The dynamic filter denies io_uring. An io_uring submission queue opens,
//! stats and reads paths (`IORING_OP_OPENAT`, `IORING_OP_OPENAT2`,
//! `IORING_OP_STATX`, ...) in the kernel without a system call the filter
//! sees, so a workload that may set up a ring bypasses the supervisor. The
//! deny-risky filter of the static mode denies the same calls with `EPERM`
//! (`crate::deny_risky_filter`), which callers such as libuv and liburing
//! read as "io_uring unavailable" and fall back from.
//!
//! The control: `io_uring_setup` succeeds in this process, without the
//! filter, so the kernel supports it and the case shows the filter's effect.
//!
//! Each test writes its full output to a unique log under
//! `target/test-logs/sandbox-seccomp/` and prints only the log path on
//! failure.

#![cfg(target_os = "linux")]

#[path = "support/supervised.rs"]
mod supervised;
mod support;

use supervised::{Exit, TestPolicy, Workload, args, describe, v};
use support::TestLog;

/// The size of `struct io_uring_params`
/// (<https://man7.org/linux/man-pages/man2/io_uring_setup.2.html>): five
/// `__u32` and three reserved `__u32` before two 40-byte offset structures.
const IO_URING_PARAMS_LEN: usize = 120;

/// `io_uring_setup`, `io_uring_enter` and `io_uring_register` fail with
/// `EPERM` under the dynamic filter, without reaching the supervisor.
#[test]
fn dynamic_filter_denies_io_uring() {
    let mut log = TestLog::new("dynamic_filter_denies_io_uring");

    let mut params = [0u8; IO_URING_PARAMS_LEN];
    // SAFETY: a zeroed `struct io_uring_params` of the size the kernel reads.
    let ring = unsafe { libc::syscall(libc::SYS_io_uring_setup, 4, params.as_mut_ptr()) };
    let control = std::io::Error::last_os_error();
    log.note(format!(
        "without the filter: io_uring_setup -> {ring} ({control})"
    ));
    assert!(
        ring >= 0,
        "io_uring_setup fails without the filter ({control}), so this kernel cannot show the \
         filter's effect on it; {}",
        log.hint()
    );
    // SAFETY: closes the ring this test opened.
    unsafe { libc::close(i32::try_from(ring).expect("a descriptor")) };

    let (policy, record) = TestPolicy::allow_all();
    let mut workload = Workload::new();
    let (params, _) = workload.out(IO_URING_PARAMS_LEN);
    let setup = workload.call(libc::SYS_io_uring_setup, args(&[v(4), params]));
    let enter = workload.call(libc::SYS_io_uring_enter, args(&[v(-1), v(0), v(0), v(0)]));
    let register = workload.call(
        libc::SYS_io_uring_register,
        args(&[v(-1), v(0), v(0), v(0)]),
    );
    let ran = workload.run_supervised(policy, &mut log);
    log.note(record.summary());

    assert_eq!(
        ran.exit,
        Exit::Code(0),
        "the child must finish; {}",
        log.hint()
    );
    for (name, step) in [
        ("io_uring_setup", setup),
        ("io_uring_enter", enter),
        ("io_uring_register", register),
    ] {
        assert_eq!(
            ran.result(step),
            Some(Err(libc::EPERM)),
            "{name} under the dynamic filter {}, expected EPERM; {}",
            describe(ran.result(step)),
            log.hint()
        );
    }
    assert!(
        record.requests().is_empty() && record.audits().is_empty(),
        "io_uring is denied in the filter and never reaches the supervisor; {}; {}",
        record.summary(),
        log.hint()
    );
}
