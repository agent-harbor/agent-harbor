// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The window between `fork` and `exec`.
//!
//! Spec: `specs/Command-Execution-Tracing.md`  "1. Self-Reporting Shim
//! Initialization" (the fork-to-exec rule).
//!
//! A child forked from a multithreaded process has only the thread that
//! called `fork`. Every lock another thread held at that moment stays held in
//! the child forever: no thread is left to release it (fork(2), "The child
//! process is created with a single thread"; signal-safety(7),
//! <https://man7.org/linux/man-pages/man7/signal-safety.7.html>). The child
//! still holds every descriptor it inherited, `O_CLOEXEC` ones included, until
//! it execs. cargo is such a process: the `jobserver` crate's `pre_exec`
//! closure makes Rust's `Command` fork and exec instead of `posix_spawn`, so
//! each rustc and clippy-driver passes through the shim's `dup2` and exec
//! hooks in a child forked while other cargo threads run. A child that waited
//! there on a lock kept the flock'd `target/debug/.cargo-lock`, and the build
//! never finished.
//!
//! What this module provides:
//!
//! - [`note_forked_child`], called by the `fork` hook in the child, and
//!   [`in_forked_child`], which every hook that can run in that window asks.
//! - Environment access for those hooks. Rust's `std::env` takes the standard
//!   library's environment lock, which a child of a Rust program can find held
//!   for good: `std::process::Command` keeps a read lock across its own `fork`
//!   and never releases it in the child, so a writer (`set_var` on another
//!   thread) queued at that moment blocks every later reader, and a
//!   `remove_var` in the child blocks on the leftover read lock itself. In a
//!   forked child [`var_os`] and [`remove_var`] use the C library's `getenv`
//!   and `unsetenv`, which take no lock that survives the fork (the child has
//!   one thread, so nothing else touches `environ`); elsewhere they are
//!   `std::env`, so a multithreaded process keeps the standard library's
//!   locking.
//!
//! Memory allocation stays allowed: glibc's `fork` takes every `malloc` arena
//! lock before it forks and resets them in the child
//! (`__malloc_fork_lock_parent` / `__malloc_fork_unlock_child`), and macOS's
//! libmalloc does the same through its fork handlers, so `malloc` in a forked
//! child cannot wait on a lock another thread held.

use std::ffi::{CStr, OsStr, OsString};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

/// The pid of this process when the shim's `fork` hook created it as a child,
/// or 0. Written only in the child, by its one thread, before it returns from
/// `fork`; a process forked from this one overwrites it with its own pid, so a
/// stale value from an ancestor never matches `getpid()`.
static FORKED_CHILD_PID: AtomicU32 = AtomicU32::new(0);

/// Whether the process that forked this one had more than one thread. Only
/// meaningful while [`in_forked_child`] holds.
static FORKED_FROM_THREADED: AtomicBool = AtomicBool::new(false);

/// `pthread_self()` of the thread that returned from the shim's `fork` hook in
/// the child. Only meaningful while [`in_forked_child`] holds.
static FORKING_THREAD: AtomicUsize = AtomicUsize::new(0);

fn current_thread() -> usize {
    // SAFETY: no preconditions. `pthread_t` is an integer on Linux and a
    // pointer on macOS; either is only compared here.
    unsafe { libc::pthread_self() as usize }
}

/// Record, in the child of a `fork` the shim's hook made, that this process
/// is that child, and whether its parent was multithreaded when it forked.
pub(crate) fn note_forked_child(parent_was_threaded: bool) {
    // SAFETY: getpid has no preconditions.
    let me = unsafe { libc::getpid() } as u32;
    FORKED_FROM_THREADED.store(parent_was_threaded, Ordering::Relaxed);
    FORKING_THREAD.store(current_thread(), Ordering::Relaxed);
    FORKED_CHILD_PID.store(me, Ordering::Relaxed);
}

/// Whether this is the thread that returned from the shim's `fork` hook in a
/// child forked from a multithreaded process. That thread does not connect to
/// the recorder (a connection the parent opened for it is used instead, see
/// `posix::my_fork`) and does not report itself: the image it execs does.
///
/// A thread the child starts later is not: a process that starts threads
/// has left the window between `fork` and `exec` (a `fork` + `exec` child
/// never starts one), so those threads connect as in any other process.
pub(crate) fn in_child_of_threaded_parent() -> bool {
    in_fork_window() && FORKED_FROM_THREADED.load(Ordering::Relaxed)
}

/// Whether this is the thread that returned from the shim's `fork` hook in
/// a child, the only thread that can run between that `fork` and an `exec`.
/// Hooks there take no blocking lock (`posix::lock_shim_state_for_update`).
pub(crate) fn in_fork_window() -> bool {
    in_forked_child() && FORKING_THREAD.load(Ordering::Relaxed) == current_thread()
}

/// Whether this process has more than one thread, asked just before it
/// forks. A process with one thread cannot gain another before the `fork`
/// it is about to make (only that thread could create it), so `false` is
/// exact; `true` errs towards treating the child as fragile.
///
/// Linux: the `num_threads` field of `/proc/self/stat`, read with plain
/// system calls into a stack buffer. macOS: `pthread_is_threaded_np`, which
/// reports whether the process ever had a second thread. Anywhere this cannot
/// be learned, `true`.
pub(crate) fn process_is_multithreaded() -> bool {
    #[cfg(target_os = "linux")]
    {
        linux_thread_count().is_none_or(|threads| threads > 1)
    }
    #[cfg(target_os = "macos")]
    {
        extern "C" {
            fn pthread_is_threaded_np() -> libc::c_int;
        }
        // SAFETY: no preconditions.
        unsafe { pthread_is_threaded_np() != 0 }
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        true
    }
}

/// The thread count from `/proc/self/stat` (proc(5): field 20,
/// `num_threads`), or `None` when it cannot be read.
#[cfg(target_os = "linux")]
fn linux_thread_count() -> Option<u64> {
    let mut buffer = [0u8; 1024];
    // SAFETY: open/read into a stack buffer of the stated size; the
    // descriptor is closed with the system call itself, not the C library's
    // `close`, which the shim hooks.
    let len = unsafe {
        let fd = libc::open(
            c"/proc/self/stat".as_ptr(),
            libc::O_RDONLY | libc::O_CLOEXEC,
        );
        if fd < 0 {
            return None;
        }
        let len = libc::read(fd, buffer.as_mut_ptr().cast(), buffer.len());
        libc::syscall(libc::SYS_close, fd);
        len
    };
    let stat = buffer.get(..usize::try_from(len).ok()?)?;
    // The command name (field 2) is parenthesised and may hold spaces or
    // parentheses; the fields after the last `)` start at field 3.
    let after_comm = stat.iter().rposition(|b| *b == b')')?;
    let field = stat[after_comm + 1..].split(|b| *b == b' ').filter(|f| !f.is_empty()).nth(17)?;
    std::str::from_utf8(field).ok()?.parse().ok()
}

/// Whether this process is a child the shim's `fork` hook created. Such a
/// process may have inherited locks that nothing will release; the hooks
/// running in it (`dup2`, `close`, the exec family) take no blocking lock and
/// read the environment through the C library.
///
/// It stays true for a child that never execs (a shell's subshell, a
/// daemon's second fork): its environment is then read through the C library
/// on the hook paths, which is correct for every single-threaded process.
pub(crate) fn in_forked_child() -> bool {
    let recorded = FORKED_CHILD_PID.load(Ordering::Relaxed);
    // SAFETY: getpid has no preconditions.
    recorded != 0 && recorded == unsafe { libc::getpid() } as u32
}

/// The longest variable name read here; the names are the shim's own, all
/// far shorter. Longer names are not looked up in a forked child.
const MAX_NAME: usize = 128;

/// `name`'s value in the process environment.
pub(crate) fn var_os(name: &str) -> Option<OsString> {
    if !in_forked_child() {
        return std::env::var_os(name);
    }
    let mut buffer = [0u8; MAX_NAME + 1];
    let name = nul_terminated(name, &mut buffer)?;
    // SAFETY: `name` is NUL-terminated; the child has one thread, so nothing
    // changes `environ` while the value is copied out.
    unsafe {
        let value = libc::getenv(name.as_ptr());
        if value.is_null() {
            return None;
        }
        Some(OsString::from_vec(
            CStr::from_ptr(value).to_bytes().to_vec(),
        ))
    }
}

/// `name`'s value as UTF-8, like `std::env::var(name).ok()`.
pub(crate) fn var(name: &str) -> Option<String> {
    var_os(name)?.into_string().ok()
}

/// Remove `name` from the process environment.
pub(crate) fn remove_var(name: &str) {
    if !in_forked_child() {
        std::env::remove_var(name);
        return;
    }
    let mut buffer = [0u8; MAX_NAME + 1];
    if let Some(name) = nul_terminated(name, &mut buffer) {
        // SAFETY: as in `var_os`.
        unsafe {
            libc::unsetenv(name.as_ptr());
        }
    }
}

/// `name` followed by a NUL in `buffer`, or `None` when it does not fit or
/// holds a NUL or `=` (which `getenv` cannot look up).
fn nul_terminated<'a>(name: &str, buffer: &'a mut [u8; MAX_NAME + 1]) -> Option<&'a CStr> {
    let bytes = OsStr::new(name).as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_NAME || bytes.iter().any(|b| *b == 0 || *b == b'=') {
        return None;
    }
    buffer[..bytes.len()].copy_from_slice(bytes);
    buffer[bytes.len()] = 0;
    CStr::from_bytes_with_nul(&buffer[..=bytes.len()]).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The thread count tells a process with one thread from one with more.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_thread_count_is_read_from_proc() {
        let before = linux_thread_count().expect("num_threads");
        let (started, finish) = (std::sync::mpsc::channel(), std::sync::mpsc::channel::<()>());
        let (started_tx, started_rx) = started;
        let (finish_tx, finish_rx) = finish;
        let helper = std::thread::spawn(move || {
            started_tx.send(()).expect("started");
            let _ = finish_rx.recv();
        });
        started_rx.recv().expect("helper started");
        assert_eq!(linux_thread_count(), Some(before + 1));
        assert!(process_is_multithreaded());
        finish_tx.send(()).expect("finish");
        helper.join().expect("helper");
    }

    /// Whether a thread started in this process (with `pthread_create`
    /// directly: `std::thread` reads `RUST_MIN_STACK` through `std::env`) is
    /// outside the fork window.
    fn another_thread_is_outside_the_window() -> bool {
        extern "C" fn probe(_: *mut libc::c_void) -> *mut libc::c_void {
            let outside = !in_fork_window() && !in_child_of_threaded_parent();
            usize::from(outside) as *mut libc::c_void
        }
        let mut thread: libc::pthread_t = unsafe { std::mem::zeroed() };
        let mut result: *mut libc::c_void = std::ptr::null_mut();
        // SAFETY: `probe` takes no argument and returns a flag; the thread is
        // joined before `result` is read.
        unsafe {
            libc::pthread_create(&mut thread, std::ptr::null(), probe, std::ptr::null_mut()) == 0
                && libc::pthread_join(thread, &mut result) == 0
                && !result.is_null()
        }
    }

    /// In a forked child the environment is read and changed through the C
    /// library, with the same answers `std::env` gives.
    #[test]
    fn a_forked_child_reads_and_changes_the_environment_without_std() {
        const NAME: &str = "AH_TEST_FORK_WINDOW_VAR";
        std::env::set_var(NAME, "value");
        // SAFETY: the child only makes the calls under test and `_exit`s.
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0, "fork");
        if pid == 0 {
            note_forked_child(true);
            let ok = in_forked_child()
                && in_fork_window()
                && in_child_of_threaded_parent()
                && another_thread_is_outside_the_window()
                && var(NAME).as_deref() == Some("value")
                && var_os("AH_TEST_FORK_WINDOW_UNSET").is_none()
                && var("BAD=NAME").is_none()
                && {
                    remove_var(NAME);
                    var_os(NAME).is_none()
                };
            // SAFETY: ends the child without running the parent's destructors.
            unsafe { libc::_exit(if ok { 0 } else { 1 }) };
        }
        let mut status = 0;
        // SAFETY: waits for the child forked above.
        unsafe { libc::waitpid(pid, &mut status, 0) };
        assert!(
            libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0,
            "the child's environment reads disagreed (status {status:#x})"
        );
        assert!(!in_forked_child(), "the parent is not a forked child");
        assert!(!in_child_of_threaded_parent());
        assert!(!in_fork_window());
        assert_eq!(
            std::env::var(NAME).as_deref(),
            Ok("value"),
            "the child's unsetenv stays in the child"
        );
        std::env::remove_var(NAME);
    }
}
