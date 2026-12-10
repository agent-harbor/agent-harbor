// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The dynamic-mode supervisor answers every stat of a descriptor: `fstat`,
//! and `statx` or `newfstatat` with an empty pathname and `AT_EMPTY_PATH`
//! (how glibc implements `fstat(3)` and how Rust's `File::metadata` reads a
//! descriptor). Such a call names no path to look up; it is about the file
//! the descriptor names. It must complete with that file's metadata, the
//! supervisor's audit entry for it must name that file, and an empty
//! pathname without `AT_EMPTY_PATH` must fail with `ENOENT` as it does
//! without the filter. A supervisor that leaves a notification unanswered
//! blocks its caller for good.
//!
//! The workload runs in a child process under the dynamic filter, served by
//! the crate's `NotificationHandler` (see `support/supervised.rs`).
//!
//! Each test writes its full output to a unique log under
//! `target/test-logs/sandbox-seccomp/` and prints only the log path on
//! failure.

#![cfg(target_os = "linux")]

#[path = "support/supervised.rs"]
mod supervised;
mod support;

use supervised::{
    Arg, Exit, Fixture, Out, Ran, TestPolicy, Workload, args, at_fdcwd, describe, read_only, v,
};
use support::TestLog;

/// What the file under test holds.
const CONTENTS: &[u8] = b"statted through a descriptor\n";

/// The `st_size` of a `struct stat` buffer.
fn stat_size(ran: &Ran, out: Out) -> i64 {
    // SAFETY: the buffer holds a `struct stat` the kernel wrote (or zeros).
    unsafe { std::ptr::read_unaligned(ran.out(out).as_ptr().cast::<libc::stat>()) }.st_size
}

/// The `stx_size` of a `struct statx` buffer.
fn statx_size(ran: &Ran, out: Out) -> i64 {
    // SAFETY: the buffer holds a `struct statx` the kernel wrote (or zeros).
    let size =
        unsafe { std::ptr::read_unaligned(ran.out(out).as_ptr().cast::<libc::statx>()) }.stx_size;
    i64::try_from(size).unwrap_or(-1)
}

/// `statx(fd, "", AT_EMPTY_PATH)`, `newfstatat(fd, "", AT_EMPTY_PATH)` and
/// `fstat(fd)` complete with the size of the file `fd` names, and each is
/// audited as a stat of that file; `newfstatat(AT_FDCWD, "", 0)` fails with
/// `ENOENT`.
#[test]
fn mediation_completes_stat_calls_on_a_descriptor() {
    let mut log = TestLog::new("mediation_completes_stat_calls_on_a_descriptor");
    let fixture = Fixture::new();
    let file = fixture.file("statted", CONTENTS);
    let (policy, record) = TestPolicy::allow_all();

    let mut workload = Workload::new();
    let file_name = workload.path(&file);
    let empty = workload.cstr(b"");
    let (statx_buffer, statx_out) = workload.out(std::mem::size_of::<libc::statx>());
    let (stat_buffer, stat_out) = workload.out(std::mem::size_of::<libc::stat>());
    let (fstat_buffer, fstat_out) = workload.out(std::mem::size_of::<libc::stat>());
    let (missing_buffer, _) = workload.out(std::mem::size_of::<libc::stat>());
    let fd = workload.before_filter(
        libc::SYS_openat,
        args(&[at_fdcwd(), file_name, read_only()]),
    );
    let statx = workload.call(
        libc::SYS_statx,
        args(&[
            Arg::Result(fd),
            empty,
            v(libc::AT_EMPTY_PATH),
            v(libc::STATX_BASIC_STATS),
            statx_buffer,
        ]),
    );
    let newfstatat = workload.call(
        libc::SYS_newfstatat,
        args(&[Arg::Result(fd), empty, stat_buffer, v(libc::AT_EMPTY_PATH)]),
    );
    let fstat = workload.call(libc::SYS_fstat, args(&[Arg::Result(fd), fstat_buffer]));
    let without_flag = workload.call(
        libc::SYS_newfstatat,
        args(&[at_fdcwd(), empty, missing_buffer, v(0)]),
    );
    let ran = workload.run_supervised(policy, &mut log);
    log.note(record.summary());

    assert_eq!(
        ran.exit,
        Exit::Code(0),
        "every call must be answered and the child must finish (statx {}, newfstatat {}, \
         fstat {}); {}",
        describe(ran.result(statx)),
        describe(ran.result(newfstatat)),
        describe(ran.result(fstat)),
        log.hint()
    );
    let size = i64::try_from(CONTENTS.len()).expect("a size");
    for (name, nr, step, reported) in [
        (
            "statx(fd, \"\", AT_EMPTY_PATH)",
            libc::SYS_statx,
            statx,
            statx_size(&ran, statx_out),
        ),
        (
            "newfstatat(fd, \"\", AT_EMPTY_PATH)",
            libc::SYS_newfstatat,
            newfstatat,
            stat_size(&ran, stat_out),
        ),
        (
            "fstat(fd)",
            libc::SYS_fstat,
            fstat,
            stat_size(&ran, fstat_out),
        ),
    ] {
        assert_eq!(
            (ran.result(step), reported),
            (Some(Ok(0)), size),
            "{name} must return 0 and the descriptor's file size; it {}; {}",
            describe(ran.result(step)),
            log.hint()
        );
        // The call is about the descriptor's file, so that is the file the
        // audit names; an audit of a failed lookup of "" would hide it.
        assert!(
            record.audited(Some(nr), "stat", &file),
            "{name} must be audited as a stat of {}; {}; {}",
            file.display(),
            record.summary(),
            log.hint()
        );
    }
    assert_eq!(
        ran.result(without_flag),
        Some(Err(libc::ENOENT)),
        "newfstatat(AT_FDCWD, \"\", 0) {}, expected ENOENT as without the filter; {}",
        describe(ran.result(without_flag)),
        log.hint()
    );
}
