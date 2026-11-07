// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The shim's `fcntl` hook passes the third argument on whole.
//!
//! Issue: `issues/2026-11-07-the-command-trace-shim-truncates-fcntl-pointer-arguments.org`.
//!
//! `fcntl` is variadic, and its third argument is an `int` for some commands
//! (`F_DUPFD`, `F_SETFD`, `F_SETFL`) and a pointer for others (`F_GETLK`,
//! `F_SETLK`, `F_OFD_SETLK`, `F_GETOWN_EX`). glibc reads it as `void *`
//! (`sysdeps/unix/sysv/linux/fcntl64.c`). A hook that declares it `int`
//! forwards only the low 32 bits of a pointer, so every record lock taken
//! under the shim failed with `EFAULT`, and SQLite reported it as a disk I/O
//! error (cargo's cache database, every `rusqlite` program).
//!
//! The case runs **this test binary** as the program under the shim: the
//! helper is a constructor, so it runs before libtest's `main`, takes a
//! record lock on a temporary file with a `struct flock` on its stack (a
//! 64-bit address on every Linux target) and reports the result as its exit
//! code. No recorder socket is set: the hook interposes whether or not the
//! shim connected, and the case is about the hook alone.
//!
//! The truncation is up to the compiler: an `int` parameter leaves the upper
//! half of its register unspecified, and only an optimized build of the old
//! hook cleared it. A debug build of the old hook passed this test, and the
//! 0.6.16 release shim failed it with `EFAULT`. To check a release shim, name
//! it in `AH_CMDTRACE_SHIM` (`ah_safety_harness::locate_command_trace_shim`).

#![cfg(target_os = "linux")]

use std::process::{Command, Stdio};

/// Selects the helper; its value is the file to lock.
const HELPER_ENV: &str = "AH_TEST_FCNTL_POINTER_HELPER";

const EXIT_LOCKED: i32 = 0;
const EXIT_FAULT: i32 = 81;
const EXIT_OTHER_ERROR: i32 = 82;

#[ctor::ctor]
fn fcntl_pointer_helper() {
    let Some(path) = std::env::var_os(HELPER_ENV) else {
        return;
    };
    let code = lock(&path);
    // SAFETY: ends the helper process before libtest starts.
    unsafe { libc::exit(code) };
}

fn lock(path: &std::ffi::OsStr) -> i32 {
    use std::os::fd::AsRawFd;
    let Ok(file) = std::fs::OpenOptions::new().read(true).write(true).open(path) else {
        return EXIT_OTHER_ERROR;
    };
    // SAFETY: an all-zero `flock` is a valid value of the C struct.
    let mut lock: libc::flock = unsafe { std::mem::zeroed() };
    lock.l_type = libc::F_WRLCK as libc::c_short;
    lock.l_whence = libc::SEEK_SET as libc::c_short;
    let fd = file.as_raw_fd();
    // SAFETY: `fd` is open for the call, and `lock` outlives both calls.
    let results = unsafe {
        [
            libc::fcntl(fd, libc::F_SETLK, &mut lock as *mut libc::flock),
            libc::fcntl(fd, libc::F_GETLK, &mut lock as *mut libc::flock),
        ]
    };
    if results.iter().all(|result| *result == 0) {
        return EXIT_LOCKED;
    }
    match std::io::Error::last_os_error().raw_os_error() {
        Some(libc::EFAULT) => EXIT_FAULT,
        _ => EXIT_OTHER_ERROR,
    }
}

#[test]
fn a_record_lock_with_a_stack_flock_succeeds_under_the_shim() {
    let shim = ah_safety_harness::locate_command_trace_shim().expect("the built shim");
    let dir = tempfile::tempdir().expect("temp dir");
    let target = dir.path().join("locked");
    std::fs::write(&target, b"x").expect("the file to lock");

    let status = Command::new(std::env::current_exe().expect("this test binary"))
        .env_clear()
        .env(HELPER_ENV, &target)
        .env("AH_CMDTRACE_LOG", "0")
        .env("LD_PRELOAD", &shim)
        .env("HOME", dir.path())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("run the helper under the shim");
    assert_eq!(
        status.code(),
        Some(EXIT_LOCKED),
        "F_SETLK/F_GETLK under the shim (81: EFAULT, the pointer was truncated)"
    );
}
