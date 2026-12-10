// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The dynamic-mode supervisor reads `execveat(dirfd, pathname, argv, envp,
//! flags)` as the kernel does: the pathname is the second argument, resolved
//! against the first, and an empty pathname with `AT_EMPTY_PATH` names the
//! descriptor itself (`fexecve(3)`). Reading the descriptor number as the
//! pathname's address crashes the supervisor or decides on garbage.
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

use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use supervised::{Arg, Exit, TestPolicy, Workload, args, at_fdcwd, describe, o_path, v};
use support::TestLog;

/// The shell the tests execute, as the kernel finds it (`/bin/sh` with its
/// symlinks resolved).
fn shell() -> PathBuf {
    std::path::Path::new("/bin/sh").canonicalize().expect("canonicalize /bin/sh")
}

/// `execveat(dirfd, name, ...)` with the shell's directory and name runs the
/// shell, and the policy is asked to execute the shell's full path; denied,
/// the same call fails with `EACCES` and runs nothing.
#[test]
fn mediation_resolves_execveat_against_its_dirfd() {
    let mut log = TestLog::new("mediation_resolves_execveat_against_its_dirfd");
    let shell = shell();
    let directory = shell.parent().expect("the shell's directory").to_path_buf();
    let name = shell.file_name().expect("the shell's name").as_bytes().to_vec();

    for allow in [true, false] {
        let (policy, record) = TestPolicy::new(move |_| allow);
        let mut workload = Workload::new();
        let directory_name = workload.path(&directory);
        let name = workload.cstr(&name);
        let argv = workload.vector(&[b"sh", b"-c", b"exit 42"]);
        let envp = workload.vector(&[]);
        let dirfd = workload.before_filter(
            libc::SYS_openat,
            args(&[at_fdcwd(), directory_name, o_path(libc::O_DIRECTORY)]),
        );
        let exec = workload.call(
            libc::SYS_execveat,
            args(&[Arg::Result(dirfd), name, argv, envp, v(0)]),
        );
        let ran = workload.run_supervised(policy, &mut log);
        log.note(format!("allow={allow}: {}", record.summary()));

        assert!(
            record.asked("execute", &shell),
            "allow={allow}: the policy must be asked to execute {}; {}; {}",
            shell.display(),
            record.summary(),
            log.hint()
        );
        if allow {
            assert_eq!(
                ran.exit,
                Exit::Code(42),
                "the allowed execveat must run the shell, which exits 42; the call {}; {}",
                describe(ran.result(exec)),
                log.hint()
            );
        } else {
            assert_eq!(
                (ran.exit, ran.result(exec)),
                (Exit::Code(0), Some(Err(libc::EACCES))),
                "the denied execveat must fail with EACCES; it {}; {}",
                describe(ran.result(exec)),
                log.hint()
            );
        }
    }
}

/// `execveat(fd, "", ..., AT_EMPTY_PATH)` runs the file the descriptor
/// names, and the policy is asked to execute that file.
#[test]
fn mediation_resolves_an_execveat_of_a_descriptor() {
    let mut log = TestLog::new("mediation_resolves_an_execveat_of_a_descriptor");
    let shell = shell();
    let (policy, record) = TestPolicy::allow_all();

    let mut workload = Workload::new();
    let shell_name = workload.path(&shell);
    let empty = workload.cstr(b"");
    let argv = workload.vector(&[b"sh", b"-c", b"exit 42"]);
    let envp = workload.vector(&[]);
    let fd = workload.before_filter(libc::SYS_openat, args(&[at_fdcwd(), shell_name, o_path(0)]));
    let exec = workload.call(
        libc::SYS_execveat,
        args(&[Arg::Result(fd), empty, argv, envp, v(libc::AT_EMPTY_PATH)]),
    );
    let ran = workload.run_supervised(policy, &mut log);
    log.note(record.summary());

    assert_eq!(
        ran.exit,
        Exit::Code(42),
        "execveat(AT_EMPTY_PATH) must run the shell, which exits 42; the call {}; {}",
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
