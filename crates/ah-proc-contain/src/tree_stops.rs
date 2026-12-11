// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The record of the stops the command supervisor sends every process of its
//! tree, for a forwarding launcher in the tree to tell them apart (macOS).
//!
//! A forwarding launcher (`ah agent start` waiting for its agent, the
//! request-capture stand-ins: [`crate::forward_signals`]) passes the stop
//! signals it receives on to its command, unless the command received the
//! signal itself — otherwise the command gets two (`specs/CLI/server.md`
//! § "Signals and exit status": "Each stop signal reaches the agent exactly
//! once"). The command supervisor's retirement signals every member of the
//! tree, the command included, so a launcher must not pass those on.
//!
//! Linux marks them in the signal itself (a queued signal with the value
//! [`crate::walk::TREE_SIGNAL`]). Darwin has no queued signals, and its
//! `siginfo_t` does not say who sent a signal that was pending: a `kill(2)`
//! delivered at once reports its sender, one that waited — blocked, or while
//! the receiver was stopped — reports `si_pid` 0, or the pid of a child whose
//! exit, stop or continue was posted meanwhile (measured on Darwin 25.5,
//! 2026-11-26). So on macOS the supervisor writes down each tree-wide stop
//! **before** it sends it: one [`ENTRY_LEN`]-byte entry (the recipient's pid
//! and the signal, native-endian `i32`s) appended to a private file
//! ([`TreeStopRecord`]), whose path it names to its command in
//! [`TREE_STOP_RECORD_ENV`]. A launcher that receives a stop counts the
//! entries for itself and that signal ([`TreeStops::take`]): each one it has
//! not yet accounted for stands for one copy that reached its command too.
//! Counting, rather than marking each delivery, keeps the arithmetic right
//! whatever order the copies arrive in: the command must receive as many as
//! the launcher received, and it was sent the recorded ones directly.
//!
//! The record is advisory, like the mark: a process that can write it (only
//! its owner, through a 0700 directory) could only make a launcher skip a
//! forward, which grants nothing it lacks.

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, AtomicU32, Ordering};

/// The environment variable through which the command supervisor names its
/// [`TreeStopRecord`] (a file's path) to the command it runs, on macOS. A
/// launcher reads it ([`tree_stop_record`]) and removes it from its own
/// command's environment.
pub const TREE_STOP_RECORD_ENV: &str = "AH_TREE_STOP_RECORD";

/// The length of one entry: the recipient's pid, then the signal.
pub const ENTRY_LEN: usize = 8;

/// The prefix of the private directory a [`TreeStopRecord`] is made in.
const DIRECTORY_PREFIX: &str = "ah-tree-stops-";

/// The path [`TREE_STOP_RECORD_ENV`] names, if any. Read it once, before
/// signals are handled (a signal handler cannot read the environment).
#[must_use]
pub fn tree_stop_record() -> Option<PathBuf> {
    std::env::var_os(TREE_STOP_RECORD_ENV)
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
}

/// The supervisor's side: a private, append-only file of the tree-wide stops
/// it sent, removed (with its 0700 directory) when this is dropped. Its
/// descriptor is close-on-exec; the tree learns only the path.
#[derive(Debug)]
pub struct TreeStopRecord {
    /// Owns the directory; removing it removes the file.
    _directory: tempfile::TempDir,
    path: PathBuf,
    file: OwnedFd,
}

impl TreeStopRecord {
    /// Make the file (`O_EXCL`, mode 0600) in a new private directory.
    pub fn new() -> io::Result<Self> {
        // 0700 explicitly: the default follows the umask.
        let directory = tempfile::Builder::new()
            .prefix(DIRECTORY_PREFIX)
            .permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700))
            .tempdir()?;
        let path = directory.path().join("stops");
        let c_path = std::ffi::CString::new(path.as_os_str().as_encoded_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in temp path"))?;
        // SAFETY: a valid NUL-terminated path; the descriptor is owned below.
        let raw = unsafe {
            libc::open(
                c_path.as_ptr(),
                libc::O_WRONLY
                    | libc::O_APPEND
                    | libc::O_CREAT
                    | libc::O_EXCL
                    | libc::O_CLOEXEC
                    | libc::O_NOFOLLOW,
                0o600 as libc::c_uint,
            )
        };
        if raw == -1 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            _directory: directory,
            path,
            // SAFETY: `open` returned a new descriptor that nothing else owns.
            file: unsafe { OwnedFd::from_raw_fd(raw) },
        })
    }

    /// The variable and value that name this record to the command.
    pub fn env(&self) -> (&'static str, &Path) {
        (TREE_STOP_RECORD_ENV, &self.path)
    }

    /// Write down that `signal` is about to be sent to `pid` as part of a
    /// tree-wide stop.
    pub fn note(&self, pid: libc::pid_t, signal: libc::c_int) -> io::Result<()> {
        note_raw(self.file.as_raw_fd(), pid, signal)
    }

    /// The descriptor entries are appended to, for [`crate::walk::Guard`]
    /// (macOS: Linux marks the signal itself).
    #[cfg(target_os = "macos")]
    pub(crate) fn raw_fd(&self) -> RawFd {
        self.file.as_raw_fd()
    }
}

/// Append one entry to the record open (`O_APPEND`) on `fd`. A single
/// `write(2)` of [`ENTRY_LEN`] bytes, so entries never interleave.
/// Async-signal-safe.
pub(crate) fn note_raw(fd: RawFd, pid: libc::pid_t, signal: libc::c_int) -> io::Result<()> {
    let mut entry = [0u8; ENTRY_LEN];
    entry[..4].copy_from_slice(&pid.to_ne_bytes());
    entry[4..].copy_from_slice(&signal.to_ne_bytes());
    loop {
        // SAFETY: a write from a valid buffer to a descriptor the caller owns.
        let written = unsafe { libc::write(fd, entry.as_ptr().cast(), ENTRY_LEN) };
        if written == ENTRY_LEN as isize {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if written >= 0 {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "short tree-stop entry",
            ));
        }
        if error.raw_os_error() != Some(libc::EINTR) {
            return Err(error);
        }
    }
}

/// The highest signal number a [`TreeStops`] counts.
const SIGNALS: usize = 32;

/// The launcher's side: the record it reads, and how many of the tree-wide
/// stops recorded for it it has accounted for, per signal. Every query is
/// async-signal-safe, so a signal handler asks it; it can live in a `static`
/// ([`Self::new`] is `const`).
#[derive(Debug)]
pub struct TreeStops {
    /// The record, open for reading; `-1` for none.
    fd: AtomicI32,
    /// Per signal, the recorded stops already accounted for.
    taken: [AtomicU32; SIGNALS],
}

impl Default for TreeStops {
    fn default() -> Self {
        Self::new()
    }
}

impl TreeStops {
    /// No record: nothing is tree-wide.
    pub const fn new() -> Self {
        Self {
            fd: AtomicI32::new(-1),
            taken: [const { AtomicU32::new(0) }; SIGNALS],
        }
    }

    /// Read the record at `path` from now on (`None`: no record), forgetting
    /// what was accounted for. Call before the handlers that ask are
    /// installed.
    pub fn open(&self, path: Option<&Path>) -> io::Result<()> {
        self.close();
        for taken in &self.taken {
            taken.store(0, Ordering::SeqCst);
        }
        let Some(path) = path else {
            return Ok(());
        };
        let c_path = std::ffi::CString::new(path.as_os_str().as_encoded_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in record path"))?;
        // SAFETY: a valid NUL-terminated path; the descriptor is kept in
        // `self.fd` and closed by `close`.
        let raw = unsafe {
            libc::open(
                c_path.as_ptr(),
                libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW,
            )
        };
        if raw == -1 {
            return Err(io::Error::last_os_error());
        }
        self.fd.store(raw, Ordering::SeqCst);
        Ok(())
    }

    /// Stop reading the record. Call after the handlers that ask are removed.
    pub fn close(&self) {
        let fd = self.fd.swap(-1, Ordering::SeqCst);
        if fd >= 0 {
            // SAFETY: the descriptor `open` stored, closed once (swapped out).
            unsafe { libc::close(fd) };
        }
    }

    /// Whether this delivery of `signal` to this process is accounted for by
    /// a tree-wide stop: the record holds more entries for this process and
    /// `signal` than were taken so far. If so, one more is taken.
    /// Async-signal-safe (`getpid`, `pread`, atomics).
    pub fn take(&self, signal: libc::c_int) -> bool {
        let Some(taken) = usize::try_from(signal).ok().and_then(|index| self.taken.get(index))
        else {
            return false;
        };
        let fd = self.fd.load(Ordering::SeqCst);
        if fd < 0 {
            return false;
        }
        // SAFETY: plain syscall.
        let recorded = count(fd, unsafe { libc::getpid() }, signal);
        let mut current = taken.load(Ordering::SeqCst);
        while recorded > current {
            match taken.compare_exchange(current, current + 1, Ordering::SeqCst, Ordering::SeqCst) {
                Ok(_) => return true,
                Err(now) => current = now,
            }
        }
        false
    }
}

impl Drop for TreeStops {
    fn drop(&mut self) {
        self.close();
    }
}

/// How many entries of the record on `fd` are for `pid` and `signal`.
/// Async-signal-safe: `pread(2)` from offset 0 into a stack buffer (it does
/// not move the descriptor's offset, so concurrent handlers do not disturb
/// each other). A trailing partial entry is not counted.
fn count(fd: RawFd, pid: libc::pid_t, signal: libc::c_int) -> u32 {
    let mut buffer = [0u8; 64 * ENTRY_LEN];
    let mut offset: libc::off_t = 0;
    let mut found = 0u32;
    loop {
        // SAFETY: reads into a valid buffer from a descriptor kept open
        // while the handlers that call this are installed.
        let read = unsafe { libc::pread(fd, buffer.as_mut_ptr().cast(), buffer.len(), offset) };
        if read < 0 {
            // SAFETY: reads this thread's errno.
            if io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return found;
        }
        let read = read as usize;
        let whole = read - read % ENTRY_LEN;
        for entry in buffer[..whole].chunks_exact(ENTRY_LEN) {
            let to = libc::pid_t::from_ne_bytes([entry[0], entry[1], entry[2], entry[3]]);
            let sent = libc::c_int::from_ne_bytes([entry[4], entry[5], entry[6], entry[7]]);
            if to == pid && sent == signal {
                found = found.saturating_add(1);
            }
        }
        if read < buffer.len() {
            return found;
        }
        offset += whole as libc::off_t;
    }
}

#[cfg(test)]
mod tests {
    //! The record and the tally against a real file; nothing is mocked.
    use super::*;

    /// Each recorded stop for this process and signal is taken once; entries
    /// for another process or signal are not this one's; with no record,
    /// nothing is tree-wide. The file is private and goes with the record.
    #[test]
    fn each_recorded_stop_is_taken_once() {
        let record = TreeStopRecord::new().expect("record");
        let (key, path) = record.env();
        assert_eq!(key, TREE_STOP_RECORD_ENV);
        let path = path.to_path_buf();
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).expect("the file").permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "the file is private: {mode:o}");
        let directory = path.parent().expect("a directory").to_path_buf();
        let mode = std::fs::metadata(&directory).expect("the directory").permissions().mode();
        assert_eq!(mode & 0o777, 0o700, "the directory is private: {mode:o}");

        let stops = TreeStops::new();
        assert!(
            !stops.take(libc::SIGTERM),
            "no record: nothing is tree-wide"
        );
        stops.open(Some(&path)).expect("open");
        assert!(!stops.take(libc::SIGTERM), "nothing recorded yet");
        // SAFETY: plain syscall.
        let me = unsafe { libc::getpid() };
        record.note(me, libc::SIGTERM).expect("note");
        record.note(me + 1, libc::SIGTERM).expect("note");
        record.note(me, libc::SIGHUP).expect("note");
        assert!(
            stops.take(libc::SIGTERM),
            "the recorded SIGTERM is tree-wide"
        );
        assert!(!stops.take(libc::SIGTERM), "it is taken once");
        assert!(stops.take(libc::SIGHUP), "the recorded SIGHUP is tree-wide");
        assert!(!stops.take(libc::SIGINT), "nothing recorded for SIGINT");
        assert!(!stops.take(0) && !stops.take(-1) && !stops.take(99));
        // More entries than one read holds.
        for _ in 0..100 {
            record.note(me + 1, libc::SIGTERM).expect("note");
        }
        record.note(me, libc::SIGTERM).expect("note");
        assert!(stops.take(libc::SIGTERM), "an entry past the first read");
        assert!(!stops.take(libc::SIGTERM));
        // Reopening forgets what was taken.
        stops.open(Some(&path)).expect("reopen");
        assert!(stops.take(libc::SIGTERM) && stops.take(libc::SIGTERM));
        assert!(!stops.take(libc::SIGTERM));
        stops.close();
        assert!(!stops.take(libc::SIGHUP), "closed: nothing is tree-wide");
        drop(record);
        assert!(!directory.exists(), "the record goes with its owner");
    }

    /// A write the kernel refuses is reported with the kernel's reason, not
    /// as a short entry.
    #[test]
    fn a_refused_write_reports_the_kernels_reason() {
        let read_only = std::fs::File::open("/dev/null").expect("open /dev/null");
        let error = note_raw(read_only.as_raw_fd(), 1, libc::SIGTERM)
            .expect_err("a descriptor open only for reading");
        assert_eq!(error.raw_os_error(), Some(libc::EBADF), "{error}");
    }

    /// An empty variable names no record.
    #[test]
    #[serial_test::serial(env)]
    fn an_empty_variable_names_no_record() {
        let previous = std::env::var_os(TREE_STOP_RECORD_ENV);
        std::env::set_var(TREE_STOP_RECORD_ENV, "");
        assert_eq!(tree_stop_record(), None);
        std::env::set_var(TREE_STOP_RECORD_ENV, "/some/where");
        assert_eq!(tree_stop_record(), Some(PathBuf::from("/some/where")));
        match previous {
            Some(value) => std::env::set_var(TREE_STOP_RECORD_ENV, value),
            None => std::env::remove_var(TREE_STOP_RECORD_ENV),
        }
    }
}
