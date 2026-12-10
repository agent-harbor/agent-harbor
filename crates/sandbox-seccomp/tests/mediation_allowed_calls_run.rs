// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A call the dynamic-mode supervisor allows has the effect it would have had
//! without the filter. An allowed open returns a working descriptor with the
//! requested flags, and creates the file when asked to. An allowed stat fills
//! the caller's buffer, an allowed access probe returns the kernel's answer,
//! and an allowed exec runs the program. A supervisor that answers "allowed"
//! with a bare `0` makes every such call return success without doing
//! anything.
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

use std::os::unix::fs::PermissionsExt;
use supervised::{
    Arg, Exit, Fixture, TestPolicy, Workload, args, at_fdcwd, describe, read_only, v,
};
use support::TestLog;

/// What the opened file holds.
const CONTENTS: &[u8] = b"read through the supervisor\n";

/// An allowed `openat` of an existing file returns a descriptor the target
/// can read, close-on-exec as it asked; an allowed `openat` with
/// `O_CREAT | O_EXCL` creates the file with the requested mode and returns a
/// descriptor the target can write.
#[test]
fn mediation_allowed_openat_returns_a_working_descriptor() {
    let mut log = TestLog::new("mediation_allowed_openat_returns_a_working_descriptor");
    let fixture = Fixture::new();
    let existing = fixture.file("existing", CONTENTS);
    let created = fixture.path("created");
    let (policy, record) = TestPolicy::allow_all();

    let mut workload = Workload::new();
    let existing_name = workload.path(&existing);
    let created_name = workload.path(&created);
    let written = workload.cstr(b"written by the target\n");
    let (buffer, read_out) = workload.out(64);
    let open = workload.call(
        libc::SYS_openat,
        args(&[at_fdcwd(), existing_name, read_only()]),
    );
    let read = workload.call(libc::SYS_read, args(&[Arg::Result(open), buffer, v(64)]));
    let fd_flags = workload.call(
        libc::SYS_fcntl,
        args(&[Arg::Result(open), v(libc::F_GETFD)]),
    );
    let create = workload.call(
        libc::SYS_openat,
        args(&[
            at_fdcwd(),
            created_name,
            v(libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_CLOEXEC),
            v(0o640),
        ]),
    );
    let write = workload.call(
        libc::SYS_write,
        args(&[
            Arg::Result(create),
            written,
            v(i64::try_from(b"written by the target\n".len()).expect("a length")),
        ]),
    );
    let ran = workload.run_supervised(policy, &mut log);
    log.note(record.summary());

    assert_eq!(
        ran.exit,
        Exit::Code(0),
        "the child must finish; {}",
        log.hint()
    );
    assert!(
        ran.result(open).is_some_and(|result| result.is_ok()),
        "the allowed openat {}; {}",
        describe(ran.result(open)),
        log.hint()
    );
    let length = ran.result(read).and_then(Result::ok).unwrap_or(-1);
    assert_eq!(
        usize::try_from(length).ok().map(|length| &ran.out(read_out)[..length]),
        Some(CONTENTS),
        "reading the descriptor {}; {}",
        describe(ran.result(read)),
        log.hint()
    );
    assert_eq!(
        ran.result(fd_flags)
            .map(|flags| flags.map(|flags| flags & i64::from(libc::FD_CLOEXEC))),
        Some(Ok(i64::from(libc::FD_CLOEXEC))),
        "the descriptor must be close-on-exec as O_CLOEXEC asked; F_GETFD {}; {}",
        describe(ran.result(fd_flags)),
        log.hint()
    );

    assert!(
        ran.result(create).is_some_and(|result| result.is_ok()),
        "the allowed openat(O_CREAT | O_EXCL) {}; {}",
        describe(ran.result(create)),
        log.hint()
    );
    assert_eq!(
        ran.result(write),
        Some(Ok(
            i64::try_from(b"written by the target\n".len()).expect("a length")
        )),
        "writing the created file {}; {}",
        describe(ran.result(write)),
        log.hint()
    );
    assert_eq!(
        std::fs::read(&created).ok().as_deref(),
        Some(&b"written by the target\n"[..]),
        "the created file must hold what the target wrote; {}",
        log.hint()
    );
    // The child inherited this process's umask (`Umask:` in
    // /proc/self/status, Linux 4.7 and later).
    let umask = std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            status
                .lines()
                .find_map(|line| line.strip_prefix("Umask:"))
                .and_then(|mask| u32::from_str_radix(mask.trim(), 8).ok())
        })
        .expect("read this process's umask");
    let mode = std::fs::metadata(&created).map(|metadata| metadata.permissions().mode() & 0o777);
    assert_eq!(
        mode.ok(),
        Some(0o640 & !umask),
        "the created file must have the requested mode less the target's umask; {}",
        log.hint()
    );
    assert!(
        record.asked("read", &existing) && record.asked("write", &created),
        "the policy must be asked to read {} and write {}; {}; {}",
        existing.display(),
        created.display(),
        record.summary(),
        log.hint()
    );
}

/// Allowed `newfstatat` and `statx` calls fill the caller's buffer with the
/// file's metadata, and allowed `faccessat` and `faccessat2` probes of a
/// missing file fail with `ENOENT`, as they do without the filter.
#[test]
fn mediation_allowed_stat_and_access_calls_run_in_the_kernel() {
    let mut log = TestLog::new("mediation_allowed_stat_and_access_calls_run_in_the_kernel");
    let fixture = Fixture::new();
    let existing = fixture.file("existing", CONTENTS);
    let missing = fixture.path("missing");
    let (policy, record) = TestPolicy::allow_all();

    let mut workload = Workload::new();
    let existing_name = workload.path(&existing);
    let missing_name = workload.path(&missing);
    let (stat_buffer, stat_out) = workload.out(std::mem::size_of::<libc::stat>());
    let (statx_buffer, statx_out) = workload.out(std::mem::size_of::<libc::statx>());
    let stat = workload.call(
        libc::SYS_newfstatat,
        args(&[at_fdcwd(), existing_name, stat_buffer, v(0)]),
    );
    let statx = workload.call(
        libc::SYS_statx,
        args(&[
            at_fdcwd(),
            existing_name,
            v(0),
            v(libc::STATX_BASIC_STATS),
            statx_buffer,
        ]),
    );
    let access = workload.call(
        libc::SYS_faccessat,
        args(&[at_fdcwd(), missing_name, v(libc::F_OK)]),
    );
    let access2 = workload.call(
        libc::SYS_faccessat2,
        args(&[at_fdcwd(), missing_name, v(libc::F_OK), v(0)]),
    );
    let ran = workload.run_supervised(policy, &mut log);
    log.note(record.summary());

    assert_eq!(
        ran.exit,
        Exit::Code(0),
        "the child must finish; {}",
        log.hint()
    );
    let size = i64::try_from(CONTENTS.len()).expect("a size");
    // SAFETY: the buffers hold the structures the kernel wrote (or zeros).
    let (stat_size, statx_size) = unsafe {
        (
            std::ptr::read_unaligned(ran.out(stat_out).as_ptr().cast::<libc::stat>()).st_size,
            std::ptr::read_unaligned(ran.out(statx_out).as_ptr().cast::<libc::statx>()).stx_size,
        )
    };
    assert_eq!(
        (ran.result(stat), stat_size),
        (Some(Ok(0)), size),
        "newfstatat must return 0 and the file's size; it {}; {}",
        describe(ran.result(stat)),
        log.hint()
    );
    assert_eq!(
        (ran.result(statx), i64::try_from(statx_size).unwrap_or(-1)),
        (Some(Ok(0)), size),
        "statx must return 0 and the file's size; it {}; {}",
        describe(ran.result(statx)),
        log.hint()
    );
    for (name, step) in [("faccessat", access), ("faccessat2", access2)] {
        assert_eq!(
            ran.result(step),
            Some(Err(libc::ENOENT)),
            "{name} of a missing file {}, expected ENOENT as without the filter; {}",
            describe(ran.result(step)),
            log.hint()
        );
    }
}

/// An allowed `execve` runs the program: `/bin/sh -c 'exit 42'` exits 42.
/// The program's own loads (the dynamic loader opening the C library) go
/// through the supervisor too.
#[test]
fn mediation_allowed_execve_runs_the_program() {
    let mut log = TestLog::new("mediation_allowed_execve_runs_the_program");
    let shell = std::path::Path::new("/bin/sh").canonicalize().expect("canonicalize /bin/sh");
    let (policy, record) = TestPolicy::allow_all();

    let mut workload = Workload::new();
    let program = workload.cstr(b"/bin/sh");
    let argv = workload.vector(&[b"sh", b"-c", b"exit 42"]);
    let envp = workload.vector(&[]);
    let exec = workload.call(libc::SYS_execve, args(&[program, argv, envp]));
    let ran = workload.run_supervised(policy, &mut log);
    log.note(record.summary());

    assert_eq!(
        ran.exit,
        Exit::Code(42),
        "the allowed execve must run the program, which exits 42; the call {}; {}",
        describe(ran.result(exec)),
        log.hint()
    );
    assert!(
        record.asked("execute", &shell),
        "the policy must be asked to execute {}; {}; {}",
        shell.display(),
        record.summary(),
        log.hint()
    );
}
