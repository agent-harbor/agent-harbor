// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Write a stand-in executable that can be executed the moment it is written.
//!
//! # Why `std::fs::write` + `chmod` is not enough
//!
//! Linux refuses to `execve(2)` a file while any process holds it open for
//! writing: the call fails with `ETXTBSY` ("Text file busy", os error 26)
//! (see `execve(2)`, ERRORS). Closing the write descriptor before the exec —
//! what `std::fs::write` does — is not sufficient in a multi-threaded test
//! process. While one test thread has the new file open, another thread may
//! spawn a process: `fork` (or the `clone` behind `posix_spawn`) copies the
//! whole descriptor table, including that write descriptor, into the child.
//! The descriptor is close-on-exec, so the child drops it when it execs its
//! program, but until then the file still has a writer, and an exec of it
//! from the first thread in that window fails with `ETXTBSY`. The window is
//! short, but `cargo test` runs many tests that spawn processes on parallel
//! threads, so a suite that writes and runs stand-ins fails intermittently.
//! The same race is described for Go in
//! <https://github.com/golang/go/issues/22315>.
//!
//! # What [`write_executable`] does instead
//!
//! The file is opened, written and closed in a forked child process that
//! performs only those system calls and exits. The write descriptor exists
//! only in that child's descriptor table, which nothing else copies; the
//! descriptor table of this process never holds it, so no process spawned by
//! another thread can inherit it. Once the child has been reaped, no process
//! has the file open for writing and it can be executed at once.
//!
//! # A file the code under test writes
//!
//! When the code under test writes the file itself (an installed hook, say)
//! and the test then executes it, the test cannot choose how it is written.
//! [`retry_while_text_file_busy`] runs the exec again while it fails with
//! `ETXTBSY`: the only processes that can hold the descriptor are children
//! forked while the file was open, and each drops it when it execs its own
//! program, so the condition clears within milliseconds.
//!
//! macOS does not refuse to execute a file that is open for writing, but the
//! helper behaves the same on every Unix so a test written on one platform
//! does not race on another.

use std::ffi::CString;
use std::io;
use std::os::unix::ffi::OsStrExt as _;
use std::path::Path;
use std::time::{Duration, Instant};

/// How long [`retry_while_text_file_busy`] keeps retrying.
const TEXT_FILE_BUSY_BUDGET: Duration = Duration::from_secs(10);

/// The pause between its attempts.
const TEXT_FILE_BUSY_PAUSE: Duration = Duration::from_millis(10);

/// The mode [`write_executable`] gives the file.
pub const EXECUTABLE_MODE: u32 = 0o755;

/// Write `contents` to `path` with mode `0o755`, so that it can be executed
/// immediately without the `ETXTBSY` race described in the
/// [module docs](self).
///
/// Like [`std::fs::write`], it creates the file or truncates an existing one;
/// the parent directory must exist. The mode is set exactly (the umask does
/// not apply).
///
/// # Errors
///
/// The error of the failed `open`, `fchmod` or `write`, or of the `fork` or
/// `waitpid` that runs them.
pub fn write_executable(path: impl AsRef<Path>, contents: impl AsRef<[u8]>) -> io::Result<()> {
    write_executable_with_mode(path, contents, EXECUTABLE_MODE)
}

/// [`write_executable`] with an explicit permission `mode` (for example
/// `0o700` for a stand-in only its owner may run).
///
/// # Errors
///
/// As [`write_executable`].
pub fn write_executable_with_mode(
    path: impl AsRef<Path>,
    contents: impl AsRef<[u8]>,
    mode: u32,
) -> io::Result<()> {
    let path = path.as_ref();
    let contents = contents.as_ref();
    // Everything the child needs is prepared before the fork: after a fork
    // in a multi-threaded process the child may only make async-signal-safe
    // calls (no allocation, no locks), see `fork(2)` and `signal-safety(7)`.
    let c_path = CString::new(path.as_os_str().as_bytes()).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} contains a NUL byte", path.display()),
        )
    })?;
    let mode = mode as libc::mode_t;

    // SAFETY: the child branch below makes only async-signal-safe system
    // calls (`open`, `fchmod`, `write`, `close`, `_exit`) on memory prepared
    // before the fork, and never returns.
    let pid = unsafe { libc::fork() };
    if pid < 0 {
        return Err(io::Error::last_os_error());
    }
    if pid == 0 {
        // SAFETY: see above; `_exit` skips every atexit handler and
        // destructor of the parent's state.
        unsafe { libc::_exit(write_in_child(&c_path, contents, mode)) }
    }

    let status = wait_for(pid)?;
    if libc::WIFEXITED(status) {
        match libc::WEXITSTATUS(status) {
            0 => Ok(()),
            errno => Err(io::Error::from_raw_os_error(errno)),
        }
    } else {
        Err(io::Error::other(format!(
            "the process writing {} ended abnormally (wait status {status:#x})",
            path.display()
        )))
    }
}

/// Run `start` — the spawn or exec of a file that was written by other means
/// than [`write_executable`] — again while it fails with `ETXTBSY`, for up to
/// ten seconds (see the [module docs](self) for why the condition is
/// transient). Any other result is returned as it is.
///
/// # Errors
///
/// The error of the last attempt.
pub fn retry_while_text_file_busy<T>(mut start: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    let deadline = Instant::now() + TEXT_FILE_BUSY_BUDGET;
    loop {
        match start() {
            Err(error)
                if error.raw_os_error() == Some(libc::ETXTBSY) && Instant::now() < deadline =>
            {
                std::thread::sleep(TEXT_FILE_BUSY_PAUSE);
            }
            result => return result,
        }
    }
}

/// The child's work: returns `0` on success, otherwise the `errno` of the
/// failed call (every errno fits the 8 bits of an exit status).
fn write_in_child(path: &CString, mut contents: &[u8], mode: libc::mode_t) -> libc::c_int {
    let errno = || io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO);
    // SAFETY: `path` is a valid NUL-terminated string; the variadic mode
    // argument is promoted to `c_uint` as `open(2)` expects.
    let fd = unsafe {
        libc::open(
            path.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC | libc::O_CLOEXEC,
            libc::c_uint::from(mode),
        )
    };
    if fd < 0 {
        return errno();
    }
    // SAFETY: `fd` is the descriptor opened above.
    if unsafe { libc::fchmod(fd, mode) } != 0 {
        return errno();
    }
    while !contents.is_empty() {
        // SAFETY: `contents` is a valid slice of the given length.
        let written = unsafe { libc::write(fd, contents.as_ptr().cast(), contents.len()) };
        if written < 0 {
            let error = errno();
            if error == libc::EINTR {
                continue;
            }
            return error;
        }
        contents = &contents[written as usize..];
    }
    // SAFETY: `fd` is the descriptor opened above, closed once.
    if unsafe { libc::close(fd) } != 0 {
        return errno();
    }
    0
}

/// Reap `pid`, retrying when a signal interrupts the wait.
fn wait_for(pid: libc::pid_t) -> io::Result<libc::c_int> {
    let mut status = 0;
    loop {
        // SAFETY: `status` is a valid out-pointer and `pid` our own child.
        if unsafe { libc::waitpid(pid, &mut status, 0) } == pid {
            return Ok(status);
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;
    use std::process::Command;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn writes_the_contents_with_the_mode_and_replaces_an_existing_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("stand-in");
        std::fs::write(&path, "a much longer previous content\n").expect("seed");
        write_executable(&path, "#!/bin/sh\necho hi\n").expect("write");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "#!/bin/sh\necho hi\n"
        );
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o755);

        write_executable_with_mode(&path, "#!/bin/sh\n", 0o700).expect("rewrite");
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
    }

    #[test]
    fn reports_the_open_error() {
        let dir = tempfile::tempdir().expect("tempdir");
        let error = write_executable(dir.path().join("missing/stand-in"), "x").unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound, "{error}");
        let error = write_executable(dir.path().join("a\0b"), "x").unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{error}");
    }

    #[test]
    fn text_file_busy_is_retried_and_other_results_are_returned() {
        let mut attempts = 0;
        let result = retry_while_text_file_busy(|| {
            attempts += 1;
            if attempts < 3 {
                Err(io::Error::from_raw_os_error(libc::ETXTBSY))
            } else {
                Ok(attempts)
            }
        });
        assert_eq!(result.unwrap(), 3);

        let mut attempts = 0;
        let error = retry_while_text_file_busy(|| -> io::Result<()> {
            attempts += 1;
            Err(io::Error::from_raw_os_error(libc::ENOENT))
        })
        .unwrap_err();
        assert_eq!(error.raw_os_error(), Some(libc::ENOENT));
        assert_eq!(attempts, 1, "only ETXTBSY is retried");
    }

    /// The race itself: while other threads spawn processes continuously,
    /// stand-ins written by the helper are executed right after it returns.
    /// With `std::fs::write` in its place this fails with `ETXTBSY` on Linux
    /// within a few hundred iterations.
    #[test]
    fn a_stand_in_runs_at_once_while_other_threads_spawn_processes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let stop = Arc::new(AtomicBool::new(false));
        let spawners: Vec<_> = (0..4)
            .map(|_| {
                let stop = Arc::clone(&stop);
                std::thread::spawn(move || {
                    while !stop.load(Ordering::Relaxed) {
                        Command::new("/bin/sh").arg("-c").arg(":").status().expect("spawn");
                    }
                })
            })
            .collect();
        let result = std::panic::catch_unwind(|| {
            // macOS has no such race, and scans every new executable before
            // its first run, which makes each iteration slow there.
            let iterations = if cfg!(target_os = "linux") { 300 } else { 20 };
            for i in 0..iterations {
                let path = dir.path().join(format!("stand-in-{i}"));
                write_executable(&path, "#!/bin/sh\nexit 0\n").expect("write");
                let status = Command::new(&path)
                    .status()
                    .unwrap_or_else(|error| panic!("exec of {} failed: {error}", path.display()));
                assert!(status.success(), "{status}");
            }
        });
        stop.store(true, Ordering::Relaxed);
        for spawner in spawners {
            spawner.join().expect("spawner");
        }
        if let Err(panic) = result {
            std::panic::resume_unwind(panic);
        }
    }
}
