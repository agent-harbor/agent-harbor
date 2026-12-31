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
//!   forked child [`var_os`] reads with the C library's `getenv`, which takes
//!   no lock in glibc (stdlib/getenv.c), and [`remove_var`] edits `environ`
//!   in place while the child still has only the thread that forked it, so
//!   nothing else touches it (a child that never exec'd and started threads
//!   of its own uses `unsetenv`, whose lock those threads take too);
//!   elsewhere they are `std::env`, so a multithreaded process keeps the
//!   standard library's locking.
//!
//!   The C library's environment *setters* (`setenv`, `unsetenv`, `putenv`,
//!   `clearenv`) are never called in that window. glibc guards them with
//!   a private lock (`envlock`, stdlib/setenv.c) that `fork` does not reset
//!   in the child, and another thread of the parent holds it whenever it is
//!   inside one of them — the shim's own exec hook among them, which
//!   consumes the one-shot passthrough marker with `std::env::remove_var`,
//!   that is `unsetenv`. A child forked at that moment that called
//!   `unsetenv` waited for ever.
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

/// Recorded in place of the pid by a child that may not ask for it
/// ([`crate::silence`]); no process has it.
const SILENT_CHILD: u32 = u32::MAX;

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
    let me = if crate::silence::is_silent() {
        SILENT_CHILD
    } else {
        // SAFETY: getpid has no preconditions.
        unsafe { libc::getpid() as u32 }
    };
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

/// Parse the `num_threads` field (field 20, i.e. index 17 after the closing
/// `)` of `comm`) from a `/proc/self/stat` byte stream using a bounded 256 B
/// stack buffer, so `fork` stays well within a small thread stack budget.
#[cfg(target_os = "linux")]
#[inline(never)]
fn parse_linux_stat_num_threads(mut read_chunk: impl FnMut(&mut [u8]) -> isize) -> Option<u64> {
    let mut buffer = [0u8; 256];
    let mut after_comm = false;
    let mut in_token = false;
    let mut field_index: usize = 0;
    let mut value: u64 = 0;
    let mut has_digit = false;
    // Track the byte offset of the last `)` seen in `comm` (a process name
    // is at most TASK_COMM_LEN = 16 bytes, so `comm` always finishes within the
    // first chunk of `/proc/self/stat`).
    loop {
        let n = read_chunk(&mut buffer);
        if n <= 0 {
            break;
        }
        let chunk = &buffer[..n as usize];
        let slice = if !after_comm {
            let Some(pos) = chunk.iter().rposition(|&b| b == b')') else {
                // `comm` must appear in the first 256 bytes of `/proc/self/stat`.
                return None;
            };
            after_comm = true;
            &chunk[pos + 1..]
        } else {
            chunk
        };

        for &b in slice {
            if b == b' ' || b == b'\n' || b == b'\t' {
                if in_token {
                    if field_index == 17 {
                        return has_digit.then_some(value);
                    }
                    field_index += 1;
                    in_token = false;
                }
            } else {
                in_token = true;
                if field_index == 17 {
                    if !b.is_ascii_digit() {
                        return None;
                    }
                    value = value.checked_mul(10)?.checked_add(u64::from(b - b'0'))?;
                    has_digit = true;
                }
            }
        }
    }
    if in_token && field_index == 17 && has_digit {
        Some(value)
    } else {
        None
    }
}

/// The thread count from `/proc/self/stat` (proc(5): field 20,
/// `num_threads`), or `None` when it cannot be read, or may not be
/// ([`crate::silence`]).
#[cfg(target_os = "linux")]
#[inline(never)]
fn linux_thread_count() -> Option<u64> {
    if crate::silence::is_silent() {
        return None;
    }
    // SAFETY: open/read into a small 256 B stack buffer; the descriptor is
    // closed with the raw system call, not the C library's `close` hook.
    let fd = unsafe {
        libc::open(
            c"/proc/self/stat".as_ptr(),
            libc::O_RDONLY | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return None;
    }
    let result = parse_linux_stat_num_threads(|buf| unsafe {
        libc::read(fd, buf.as_mut_ptr().cast(), buf.len())
    });
    unsafe {
        libc::syscall(libc::SYS_close, fd);
    }
    result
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
    if recorded == 0 {
        return false;
    }
    // A silent process may not ask for its pid. The record is its own, or its
    // parent's if it was forked past the hook: a forked child either way.
    if crate::silence::is_silent() {
        return true;
    }
    // SAFETY: getpid has no preconditions.
    recorded == unsafe { libc::getpid() } as u32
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
///
/// In a forked child that still has only the thread that forked it, the
/// entries are removed from `environ` in place, without the C library's
/// `unsetenv` (see the module comment): no allocation, no lock, nothing
/// freed.
pub(crate) fn remove_var(name: &str) {
    if !in_forked_child() {
        std::env::remove_var(name);
        return;
    }
    let mut buffer = [0u8; MAX_NAME + 1];
    let Some(name) = nul_terminated(name, &mut buffer) else {
        return;
    };
    if child_has_started_threads() {
        // A forked child that never exec'd and has started threads of its
        // own (`in_forked_child` stays true there) has left the window: its
        // other threads may be inside the C library's setters, so an edit of
        // `environ` without their lock could race with one that reallocates
        // the array. `unsetenv` takes that lock, as those threads do.
        // SAFETY: `name` is NUL-terminated.
        unsafe { libc::unsetenv(name.as_ptr()) };
        return;
    }
    // SAFETY: the child still has only the thread that forked it, so nothing
    // else reads or changes `environ` while it is edited; `name` holds no `=`.
    unsafe { remove_from_environ(name.to_bytes()) };
}

/// Whether a forked child has more threads than the one that returned from
/// `fork`. Linux: `num_threads` in `/proc/self/stat`; when it cannot be read
/// the child is taken to have one, so the window is never left open to the
/// lock `unsetenv` could wait on for ever. Elsewhere: `false` (macOS's
/// `pthread_is_threaded_np` reports whether the process ever had a second
/// thread, so it cannot tell).
fn child_has_started_threads() -> bool {
    #[cfg(target_os = "linux")]
    {
        linux_thread_count().is_some_and(|threads| threads > 1)
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

extern "C" {
    /// The process environment (environ(7)); the C library's setters and
    /// `std::process::Command`'s child (which points it at the environment
    /// it was given) change where it points, never this code.
    static mut environ: *mut *mut libc::c_char;
}

/// Drop every `name=...` entry from `environ`, moving the later pointers down
/// over it and the NULL terminator with them, as glibc's `unsetenv` does
/// (every entry for the name goes, not only the first). The strings are left
/// where they are: the array may point into memory nobody here owns (the
/// initial stack, the parent's allocations), so nothing is freed, and the
/// array only shrinks, so nothing is allocated.
///
/// # Safety
///
/// No other thread may read or change `environ` meanwhile, and `name` must
/// hold no `=`.
unsafe fn remove_from_environ(name: &[u8]) {
    // SAFETY: the caller rules out concurrent use; `environ` is NULL or a
    // NULL-terminated array of NUL-terminated strings (environ(7)), and the
    // writes stay within that array, at or behind the read position.
    unsafe {
        let mut read = environ;
        if read.is_null() {
            return;
        }
        let mut write = read;
        while !(*read).is_null() {
            let entry = *read;
            if !entry_is_for(entry, name) {
                *write = entry;
                write = write.add(1);
            }
            read = read.add(1);
        }
        *write = std::ptr::null_mut();
    }
}

/// Whether the environment entry `entry` (`NAME=value`) is `name`'s.
///
/// # Safety
///
/// `entry` must be a NUL-terminated string.
unsafe fn entry_is_for(entry: *const libc::c_char, name: &[u8]) -> bool {
    // `c_char` is `i8` on x86_64 and Apple targets but `u8` on Linux aarch64,
    // so the bytes are read through a `u8` view of the pointer rather than
    // cast one by one: a per-byte `as u8` is needed where `c_char` is signed
    // and is an `unnecessary_cast` lint error where it is not.
    let entry = entry.cast::<u8>();
    // SAFETY: each byte read is at or before `entry`'s NUL: the loop stops at
    // the first byte that differs from `name`, and `name` holds no NUL.
    unsafe {
        for (offset, expected) in name.iter().enumerate() {
            if *entry.add(offset) != *expected {
                return false;
            }
        }
        *entry.add(name.len()) == b'='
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

    /// In a forked child the environment is read through the C library and
    /// changed in place, with the same answers `std::env` gives.
    #[test]
    fn a_forked_child_reads_and_changes_the_environment_without_std() {
        const NAME: &str = "AH_TEST_FORK_WINDOW_VAR";
        // A name that `NAME` is a prefix of, and one that is a prefix of
        // `NAME`: neither entry is `NAME`'s, so both survive its removal.
        const LONGER: &str = "AH_TEST_FORK_WINDOW_VAR_LONGER";
        const SHORTER: &str = "AH_TEST_FORK_WINDOW_VA";
        std::env::set_var(NAME, "value");
        std::env::set_var(LONGER, "longer");
        std::env::set_var(SHORTER, "shorter");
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
                }
                && var(LONGER).as_deref() == Some("longer")
                && var(SHORTER).as_deref() == Some("shorter")
                && {
                    // Removing what is not there changes nothing.
                    remove_var(NAME);
                    remove_var("AH_TEST_FORK_WINDOW_UNSET");
                    var(LONGER).as_deref() == Some("longer")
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
            "the child's removal stays in the child"
        );
        std::env::remove_var(NAME);
        std::env::remove_var(LONGER);
        std::env::remove_var(SHORTER);
    }

    /// Every entry for the name goes, duplicates included (a program may
    /// build its own `environ` with them), the others keep their order, and
    /// the array stays NULL-terminated. Run on an array of the test's own,
    /// pointed to from `environ` in a forked child so the process's real
    /// environment is never touched.
    #[test]
    fn removal_from_environ_drops_every_entry_for_the_name_in_place() {
        // SAFETY: the child is single-threaded (the fork leaves it one
        // thread) and only makes the calls under test before `_exit`.
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0, "fork");
        if pid == 0 {
            let mut entries: [*mut libc::c_char; 6] = [
                c"A=1".as_ptr().cast_mut(),
                c"DUP=first".as_ptr().cast_mut(),
                c"DUPLICATE=kept".as_ptr().cast_mut(),
                c"DUP=second".as_ptr().cast_mut(),
                c"B=2".as_ptr().cast_mut(),
                std::ptr::null_mut(),
            ];
            // SAFETY: one thread; `entries` outlives every use of `environ`
            // below, which ends with `_exit`.
            let ok = unsafe {
                environ = entries.as_mut_ptr();
                remove_from_environ(b"DUP");
                let left: Vec<&[u8]> = entries
                    .iter()
                    .take_while(|entry| !entry.is_null())
                    .map(|entry| CStr::from_ptr(*entry).to_bytes())
                    .collect();
                left == [&b"A=1"[..], b"DUPLICATE=kept", b"B=2"] && entries[3].is_null()
            };
            // SAFETY: ends the child without running the parent's destructors.
            unsafe { libc::_exit(if ok { 0 } else { 1 }) };
        }
        let mut status = 0;
        // SAFETY: waits for the child forked above.
        unsafe { libc::waitpid(pid, &mut status, 0) };
        assert!(
            libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0,
            "the in-place removal left the wrong entries (status {status:#x})"
        );
    }

    /// A forked child that has started a thread of its own has left the
    /// window, and removes a variable with the C library's lock-taking
    /// `unsetenv` rather than editing `environ` under that thread.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_forked_child_with_its_own_thread_still_removes_the_variable() {
        const NAME: &str = "AH_TEST_FORK_WINDOW_THREADED_VAR";
        std::env::set_var(NAME, "value");
        // SAFETY: the child only makes the calls under test and `_exit`s.
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0, "fork");
        if pid == 0 {
            extern "C" fn wait_for_release(fd: *mut libc::c_void) -> *mut libc::c_void {
                let mut byte = 0u8;
                // SAFETY: reads one byte from the pipe passed as the argument.
                unsafe { libc::read(fd as usize as libc::c_int, (&raw mut byte).cast(), 1) };
                std::ptr::null_mut()
            }
            note_forked_child(true);
            let mut fds = [0 as libc::c_int; 2];
            let mut thread: libc::pthread_t = unsafe { std::mem::zeroed() };
            // SAFETY: a pipe and a thread (started with `pthread_create`
            // directly, as `std::thread` reads the environment through
            // `std::env`) that waits on it; it is released and joined before
            // the child exits.
            let ok = unsafe {
                libc::pipe(fds.as_mut_ptr()) == 0
                    && libc::pthread_create(
                        &mut thread,
                        std::ptr::null(),
                        wait_for_release,
                        fds[0] as usize as *mut libc::c_void,
                    ) == 0
                    && {
                        let ok = child_has_started_threads() && {
                            remove_var(NAME);
                            var_os(NAME).is_none()
                        };
                        libc::write(fds[1], [0u8].as_ptr().cast(), 1);
                        libc::pthread_join(thread, std::ptr::null_mut());
                        ok
                    }
            };
            // SAFETY: ends the child without running the parent's destructors.
            unsafe { libc::_exit(if ok { 0 } else { 1 }) };
        }
        let mut status = 0;
        // SAFETY: waits for the child forked above.
        unsafe { libc::waitpid(pid, &mut status, 0) };
        std::env::remove_var(NAME);
        assert!(
            libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0,
            "the threaded child did not remove the variable (status {status:#x})"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn parse_linux_stat_handles_parens_and_chunk_boundaries() {
        let sample =
            b"12345 (my (proc)) S 1 12345 12345 0 -1 4194304 100 0 0 0 1 2 0 0 20 0 7 0 123456\n";
        // Single-shot read
        let mut off = 0usize;
        let full = parse_linux_stat_num_threads(|buf| {
            if off >= sample.len() {
                return 0;
            }
            let take = (sample.len() - off).min(buf.len());
            buf[..take].copy_from_slice(&sample[off..off + take]);
            off += take;
            take as isize
        });
        assert_eq!(full, Some(7));

        // Chunked reads across field boundaries (first chunk covers `(comm)`).
        let mut off2 = 0usize;
        let mut first = true;
        let chunked = parse_linux_stat_num_threads(|buf| {
            if off2 >= sample.len() {
                return 0;
            }
            let max_chunk = if first {
                first = false;
                24
            } else {
                5
            };
            let take = (sample.len() - off2).min(buf.len()).min(max_chunk);
            buf[..take].copy_from_slice(&sample[off2..off2 + take]);
            off2 += take;
            take as isize
        });
        assert_eq!(chunked, Some(7));
        assert!(linux_thread_count().is_some_and(|n| n >= 1));
    }
}
