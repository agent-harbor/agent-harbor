// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The dynamic-mode supervisor resolves a relative pathname the way the
//! kernel would for the target: against the directory descriptor the call
//! names, or against the target's working directory for `AT_FDCWD`. It does
//! not resolve it against its own working directory.
//!
//! The child changes into one directory and holds a descriptor of another,
//! both before it installs the filter, and each holds a file of the same
//! name with different contents. The supervisor runs in the test process,
//! whose working directory holds no such file.
//!
//! Each test writes its full output to a unique log under
//! `target/test-logs/sandbox-seccomp/` and prints only the log path on
//! failure.

#![cfg(target_os = "linux")]

#[path = "support/supervised.rs"]
mod supervised;
mod support;

use supervised::{
    Arg, Exit, Fixture, TestPolicy, Workload, args, at_fdcwd, describe, o_path, read_only, v,
};
use support::TestLog;

/// The file name both directories hold.
const NAME: &str = "sandbox-seccomp-mediation-dirfd-name";

/// `openat(dirfd, "name")` opens the file in the dirfd's directory and
/// `openat(AT_FDCWD, "name")` the one in the target's working directory; the
/// policy is asked about each by its full path. A `newfstatat` relative to the
/// dirfd reads the dirfd's file too, and is audited under its full path.
#[test]
fn mediation_resolves_relative_paths_against_the_dirfd_and_the_targets_cwd() {
    let mut log =
        TestLog::new("mediation_resolves_relative_paths_against_the_dirfd_and_the_targets_cwd");
    let fixture = Fixture::new();
    let by_dirfd = fixture.dir("by-dirfd");
    let by_cwd = fixture.dir("by-cwd");
    let dirfd_file = fixture.file(&format!("by-dirfd/{NAME}"), b"through the dirfd\n");
    let cwd_file = fixture.file(&format!("by-cwd/{NAME}"), b"through the cwd\n");
    assert!(
        !std::env::current_dir().expect("the supervisor's cwd").join(NAME).exists(),
        "the supervisor's working directory must not hold {NAME}"
    );
    let (policy, record) = TestPolicy::allow_all();

    let mut workload = Workload::new();
    let cwd_path = workload.path(&by_cwd);
    let dir_path = workload.path(&by_dirfd);
    let name = workload.cstr(NAME.as_bytes());
    let (dirfd_buffer, dirfd_read) = workload.out(64);
    let (cwd_buffer, cwd_read) = workload.out(64);
    let (stat_buffer, stat_out) = workload.out(std::mem::size_of::<libc::stat>());
    workload.before_filter(libc::SYS_chdir, args(&[cwd_path]));
    let dirfd = workload.before_filter(
        libc::SYS_openat,
        args(&[at_fdcwd(), dir_path, o_path(libc::O_DIRECTORY)]),
    );
    let open_dirfd = workload.call(
        libc::SYS_openat,
        args(&[Arg::Result(dirfd), name, read_only()]),
    );
    let read_dirfd = workload.call(
        libc::SYS_read,
        args(&[Arg::Result(open_dirfd), dirfd_buffer, v(64)]),
    );
    let open_cwd = workload.call(libc::SYS_openat, args(&[at_fdcwd(), name, read_only()]));
    let read_cwd = workload.call(
        libc::SYS_read,
        args(&[Arg::Result(open_cwd), cwd_buffer, v(64)]),
    );
    let stat = workload.call(
        libc::SYS_newfstatat,
        args(&[Arg::Result(dirfd), name, stat_buffer, v(0)]),
    );
    let ran = workload.run_supervised(policy, &mut log);
    log.note(record.summary());

    assert_eq!(
        ran.exit,
        Exit::Code(0),
        "the child must finish; {}",
        log.hint()
    );
    for (what, open, read, out, expected) in [
        (
            "openat(dirfd)",
            open_dirfd,
            read_dirfd,
            dirfd_read,
            &b"through the dirfd\n"[..],
        ),
        (
            "openat(AT_FDCWD)",
            open_cwd,
            read_cwd,
            cwd_read,
            &b"through the cwd\n"[..],
        ),
    ] {
        assert!(
            ran.result(open).is_some_and(|result| result.is_ok()),
            "{what} {}; {}",
            describe(ran.result(open)),
            log.hint()
        );
        let length = usize::try_from(ran.result(read).and_then(Result::ok).unwrap_or(0))
            .expect("a read length");
        assert_eq!(
            &ran.out(out)[..length],
            expected,
            "{what} must open the file relative to the target's directory; {}",
            log.hint()
        );
    }
    for path in [&dirfd_file, &cwd_file] {
        assert!(
            record.asked("read", path),
            "the policy must be asked about {}; {}; {}",
            path.display(),
            record.summary(),
            log.hint()
        );
    }

    assert_eq!(
        ran.result(stat),
        Some(Ok(0)),
        "newfstatat(dirfd) {}; {}",
        describe(ran.result(stat)),
        log.hint()
    );
    // SAFETY: the buffer holds a `struct stat` the kernel wrote.
    let stat_size =
        unsafe { std::ptr::read_unaligned(ran.out(stat_out).as_ptr().cast::<libc::stat>()) }
            .st_size;
    assert_eq!(
        stat_size,
        i64::try_from(b"through the dirfd\n".len()).expect("a size"),
        "newfstatat(dirfd) must read the dirfd's file; {}",
        log.hint()
    );
    let audited = record.audits().iter().any(|entry| {
        entry.details.get("resolved_path").and_then(|path| path.as_str())
            == Some(&*dirfd_file.to_string_lossy())
    });
    assert!(
        audited,
        "the stat must be audited under {}; {}; {}",
        dirfd_file.display(),
        record.summary(),
        log.hint()
    );
}
