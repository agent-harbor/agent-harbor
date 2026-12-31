// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `close_range` and `closefrom` for a C library that lacks them.
//!
//! The shim exports both symbols, so a program reaches its hooks whenever it
//! calls them, including one that probes for them at run time (a weak
//! reference, `dlsym`) on a glibc older than 2.34, where neither exists. There
//! `dlsym(RTLD_NEXT)` finds nothing and forwarding the call would abort the
//! program. The hooks forward only when the next definition exists and
//! otherwise do the work here, with raw system calls only: these run in
//! forked children before `exec` (Python's `subprocess` closes inherited
//! descriptors this way), where nothing that locks or allocates is safe.

use std::ffi::CStr;
use std::sync::atomic::{AtomicU8, Ordering};

/// Whether the next definition of a symbol exists, resolved once in a
/// constructor.
pub(crate) struct OptionalNext {
    name: &'static CStr,
    state: AtomicU8,
}

const PRESENT: u8 = 1;
const MISSING: u8 = 2;

impl OptionalNext {
    pub(crate) const fn new(name: &'static CStr) -> Self {
        Self {
            name,
            state: AtomicU8::new(0),
        }
    }

    /// Look the symbol up. Only from a constructor: `dlsym` takes the
    /// loader's lock, which a hook in a forked child may find held forever by
    /// a thread that does not exist there.
    fn resolve(&self) {
        // SAFETY: dlsym with RTLD_NEXT and a NUL-terminated name.
        let found = unsafe { !libc::dlsym(libc::RTLD_NEXT, self.name.as_ptr()).is_null() };
        self.state.store(if found { PRESENT } else { MISSING }, Ordering::Release);
    }

    /// Whether a hook may forward to the next definition. Never looks it up:
    /// before the constructor ran this is `false`, and the hook makes the
    /// system call itself, which is what the C library would do.
    pub(crate) fn present(&self) -> bool {
        self.state.load(Ordering::Acquire) == PRESENT
    }
}

pub(crate) static NEXT_CLOSE_RANGE: OptionalNext = OptionalNext::new(c"close_range");
pub(crate) static NEXT_CLOSEFROM: OptionalNext = OptionalNext::new(c"closefrom");

#[ctor::ctor]
fn resolve_optional_next() {
    NEXT_CLOSE_RANGE.resolve();
    NEXT_CLOSEFROM.resolve();
}

/// `close_range(2)` as a system call: `-1` with `errno` `ENOSYS` on a kernel
/// older than 5.9, as glibc's own wrapper reports it.
pub(crate) fn close_range_syscall(
    first: libc::c_uint,
    last: libc::c_uint,
    flags: libc::c_int,
) -> libc::c_int {
    // SAFETY: close_range takes plain integers.
    unsafe {
        libc::syscall(libc::SYS_close_range, first, last, flags as libc::c_uint) as libc::c_int
    }
}

/// `closefrom(3)` without the C library's: `close_range(2)`, else every
/// descriptor `/proc/self/fd` lists, else every number below the descriptor
/// limit. Like glibc's, it cannot fail.
pub(crate) fn closefrom_fallback(lowfd: libc::c_int) {
    let low = lowfd.max(0);
    if close_range_syscall(low as libc::c_uint, libc::c_uint::MAX, 0) == 0 {
        return;
    }
    if !close_listed_descriptors_from(low) {
        close_descriptors_below_limit_from(low);
    }
}

/// Close every descriptor at or above `low` that `/proc/self/fd` lists.
/// `false` when the directory cannot be read (no `/proc`).
///
/// Uses a bounded 256 B stack buffer (each `/proc/self/fd` dirent is at most
/// ~32 B) so `closefrom` stays well within a small thread stack budget.
#[inline(never)]
pub(crate) fn close_listed_descriptors_from(low: libc::c_int) -> bool {
    // SAFETY: raw system calls on a small stack buffer and on a descriptor
    // this function opens and closes itself.
    unsafe {
        let dir = libc::syscall(
            libc::SYS_openat,
            libc::AT_FDCWD,
            c"/proc/self/fd".as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
        ) as libc::c_int;
        if dir < 0 {
            return false;
        }
        // Closing while listing can make the kernel skip entries, so list
        // again from the start until a pass closes nothing.
        loop {
            let mut closed_any = false;
            let mut buf = [0u8; 256];
            loop {
                let n = libc::syscall(libc::SYS_getdents64, dir, buf.as_mut_ptr(), buf.len());
                if n <= 0 {
                    break;
                }
                let mut offset = 0usize;
                while offset < n as usize {
                    // struct linux_dirent64 { u64 d_ino; i64 d_off;
                    //   u16 d_reclen; u8 d_type; char d_name[]; }
                    let record = buf.as_ptr().add(offset);
                    let reclen = std::ptr::read_unaligned(record.add(16) as *const u16) as usize;
                    if reclen == 0 {
                        break;
                    }
                    if let Some(fd) = parse_descriptor(record.add(19), reclen.saturating_sub(19)) {
                        if fd >= low && fd != dir {
                            libc::syscall(libc::SYS_close, fd);
                            closed_any = true;
                        }
                    }
                    offset += reclen;
                }
            }
            if !closed_any || libc::lseek(dir, 0, libc::SEEK_SET) != 0 {
                break;
            }
        }
        libc::syscall(libc::SYS_close, dir);
        true
    }
}

/// A `/proc/self/fd` entry name (decimal digits, NUL-terminated) as a
/// descriptor; `None` for `.`, `..` and anything else.
///
/// # Safety
///
/// `name` must be readable for `max` bytes.
unsafe fn parse_descriptor(name: *const u8, max: usize) -> Option<libc::c_int> {
    let mut value: libc::c_int = 0;
    let mut digits = 0;
    for i in 0..max {
        let byte = *name.add(i);
        if byte == 0 {
            break;
        }
        if !byte.is_ascii_digit() {
            return None;
        }
        value = value.checked_mul(10)?.checked_add(libc::c_int::from(byte - b'0'))?;
        digits += 1;
    }
    (digits > 0).then_some(value)
}

/// Close every number from `low` up to the soft descriptor limit.
pub(crate) fn close_descriptors_below_limit_from(low: libc::c_int) {
    // SAFETY: getrlimit into a zeroed rlimit, then close on plain integers.
    unsafe {
        let mut limit: libc::rlimit = std::mem::zeroed();
        let end = if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) == 0 {
            libc::c_int::try_from(limit.rlim_cur).unwrap_or(libc::c_int::MAX)
        } else {
            1024
        };
        for fd in low..end {
            libc::syscall(libc::SYS_close, fd);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Run `body` in a forked child and return its exit code. The child only
    /// makes system calls and `_exit`s, so forking a threaded test is safe.
    fn in_child(body: fn() -> i32) -> i32 {
        // SAFETY: the child runs async-signal-safe code only.
        unsafe {
            let pid = libc::fork();
            assert!(pid >= 0, "fork");
            if pid == 0 {
                libc::_exit(body());
            }
            let mut status = 0;
            assert_eq!(libc::waitpid(pid, &mut status, 0), pid);
            assert!(libc::WIFEXITED(status), "the child did not exit: {status}");
            libc::WEXITSTATUS(status)
        }
    }

    fn is_open(fd: libc::c_int) -> bool {
        // SAFETY: F_GETFD on any integer.
        unsafe { libc::fcntl(fd, libc::F_GETFD) != -1 }
    }

    /// Open `/dev/null` at 600, 601 and 650 and at 590, then close from 600
    /// with `close`. Exit 0 when exactly 600 and up are gone. Never panics:
    /// a panic would unwind into the forked copy of the test harness.
    fn close_from_600_with(close: fn(libc::c_int) -> bool) -> i32 {
        // SAFETY: plain descriptor operations in the forked child.
        unsafe {
            let null = libc::open(c"/dev/null".as_ptr(), libc::O_RDONLY);
            if null < 0 {
                return 10;
            }
            for fd in [590, 600, 601, 650] {
                if libc::dup2(null, fd) != fd {
                    return 11;
                }
            }
        }
        if !close(600) {
            return 3;
        }
        if [600, 601, 650].into_iter().any(is_open) {
            return 1;
        }
        if !is_open(590) {
            return 2;
        }
        0
    }

    #[test]
    fn listing_proc_self_fd_closes_exactly_the_range() {
        assert_eq!(
            in_child(|| close_from_600_with(close_listed_descriptors_from)),
            0
        );
    }

    #[test]
    fn walking_to_the_descriptor_limit_closes_exactly_the_range() {
        assert_eq!(
            in_child(|| close_from_600_with(|low| {
                close_descriptors_below_limit_from(low);
                true
            })),
            0
        );
    }

    #[test]
    fn the_closefrom_fallback_closes_exactly_the_range() {
        assert_eq!(
            in_child(|| close_from_600_with(|low| {
                closefrom_fallback(low);
                true
            })),
            0
        );
    }

    /// What a glibc older than 2.34 looks like to the hooks.
    #[test]
    fn a_missing_next_definition_is_reported_missing() {
        static ABSENT: OptionalNext = OptionalNext::new(c"ah_cmdtrace_no_such_symbol");
        assert!(!ABSENT.present(), "unresolved");
        ABSENT.resolve();
        assert!(!ABSENT.present(), "resolved");
        NEXT_CLOSE_RANGE.resolve();
        assert!(
            NEXT_CLOSE_RANGE.present(),
            "glibc 2.34+ defines close_range"
        );
    }

    #[test]
    fn descriptor_names_parse_and_dot_entries_do_not() {
        // SAFETY: each name is a NUL-terminated byte string.
        unsafe {
            assert_eq!(parse_descriptor(c"1000".as_ptr().cast(), 5), Some(1000));
            assert_eq!(parse_descriptor(c".".as_ptr().cast(), 2), None);
            assert_eq!(parse_descriptor(c"..".as_ptr().cast(), 3), None);
            assert_eq!(parse_descriptor(c"".as_ptr().cast(), 1), None);
        }
    }
}
