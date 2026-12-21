// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The per-process state the manager keeps for a command **the agent put in
//! the background itself** (`specs/Agent-Anti-Halting.md` § "A command the
//! agent backgrounded itself").
//!
//! Such a command is registered, never taken over. The agent still owns it:
//! no synthetic exit code was returned, its tool call (or its own background
//! bookkeeping) still reads it, and nothing about it may change. So, unlike a
//! [`TakenOver`](crate::taken_over::TakenOver) entry, this one:
//!
//! * holds the tree through [`TreeContainment::attach_expecting`], the
//!   identity-pinned walk alone, which observes and signals the tree where it
//!   stands and moves nothing into a cgroup;
//! * has no terminal of Agent Harbor's, so keys cannot be sent to it; and
//! * has no auto-termination deadline: it is ended only by `ah agent kill` or
//!   by session-end teardown.
//!
//! Its view, where it has one, is the file its standard output is written to
//! (Claude Code points a background command's standard output at a file it
//! names in its report). The file is opened once, at registration — on Linux
//! through the command's own descriptor 1 (`/proc/<pid>/fd/1`), checked to be
//! the file the report named — and read through that descriptor from then on:
//! whatever is put at the path later is never opened. Every operation on the
//! file runs on a thread of its own that the manager waits on for at most
//! [`FILE_IO_TIMEOUT`]: a file on a mount that stops answering (a FUSE or
//! network filesystem the agent chose) costs a view, never the monitor that
//! answers every other request.

#![cfg(unix)]

use std::fs::{File, OpenOptions};
use std::os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use crate::containment::{DEFAULT_FORCE_TIMEOUT, DEFAULT_GRACEFUL_TIMEOUT, TreeContainment};

/// How much of the end of an output file a view reads at most. A view shows
/// the most recent lines; reading the whole file of a command that has
/// written gigabytes would make each `pty-snapshot` cost that much.
pub(crate) const OUTPUT_TAIL_BYTES: u64 = 64 * 1024;

/// How long the manager waits for one operation on an output file. A local
/// file answers in microseconds; one that takes this long is on a mount that
/// may never answer, and the file gets no view from then on.
pub(crate) const FILE_IO_TIMEOUT: Duration = Duration::from_secs(2);

/// The most commands the agent backgrounded itself that one session's manager
/// holds. Each holds a descriptor and is walked on every watchdog tick; a
/// session that backgrounds more is refused further registrations.
pub(crate) const MAX_AGENT_OWNED: usize = 256;

/// The most output-file operations that may be running at once in this
/// process. A thread blocked on a mount that stopped answering may never
/// return; once this many are outstanding, no further operation is started
/// (and none is waited for), so a session that keeps naming files on such a
/// mount costs at most this many threads and gets no view, never an
/// unbounded number of threads or repeated waits on the monitor.
pub(crate) const MAX_FILE_OPERATIONS: usize = 4;

/// Output-file operations running now, in this process.
static FILE_OPERATIONS: AtomicUsize = AtomicUsize::new(0);

/// Decrements [`FILE_OPERATIONS`] when the operation's thread finishes.
struct OperationSlot;

impl Drop for OperationSlot {
    fn drop(&mut self) {
        FILE_OPERATIONS.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Run `work` on a thread of its own and wait for it at most
/// [`FILE_IO_TIMEOUT`]. `None` when it failed, did not finish in time (it is
/// then left to finish, or not, on its own), or could not start because
/// [`MAX_FILE_OPERATIONS`] are still running.
fn off_thread<T: Send + 'static>(work: impl FnOnce() -> Option<T> + Send + 'static) -> Option<T> {
    if FILE_OPERATIONS
        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |running| {
            (running < MAX_FILE_OPERATIONS).then_some(running + 1)
        })
        .is_err()
    {
        return None;
    }
    let slot = OperationSlot;
    let (sender, receiver) = std::sync::mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("ah-bg-output-file".to_string())
        .spawn(move || {
            let _slot = slot;
            let _ = sender.send(work());
        })
        .ok()?;
    receiver.recv_timeout(FILE_IO_TIMEOUT).ok().flatten()
}

/// The flags every open of an output file uses: it never blocks (a FIFO would
/// wait for a writer), never follows a link in its last component, never
/// makes a terminal the recorder's controlling terminal, and is not inherited.
const OPEN_FLAGS: libc::c_int =
    libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_NOCTTY | libc::O_CLOEXEC;

/// The manager-held state of one agent-owned background command.
#[derive(Debug)]
pub(crate) struct AgentOwned {
    /// The tree, observed and signalled where it stands (identity-pinned).
    pub(crate) containment: TreeContainment,
    /// The file its standard output is written to, when the agent's report
    /// named one.
    pub(crate) output: Option<OutputFile>,
}

/// A command's output file, held open from registration on.
#[derive(Debug)]
pub(crate) struct OutputFile {
    file: Arc<File>,
    /// Set once an operation on the file did not finish in time: it gets no
    /// view from then on, so a mount that stopped answering costs one waiting
    /// thread, not one per request.
    stalled: AtomicBool,
}

impl OutputFile {
    fn held(file: File) -> Self {
        Self {
            file: Arc::new(file),
            stalled: AtomicBool::new(false),
        }
    }

    /// Open the regular file at `path` for reading, or `None` when it cannot
    /// be opened (in time) or is not a regular file.
    ///
    /// The path is checked to be a regular file (not following a link) before
    /// the open, which uses [`OPEN_FLAGS`], and the descriptor after it, so
    /// whatever the path named in between is refused.
    #[cfg_attr(
        target_os = "linux",
        allow(
            dead_code,
            reason = "Linux opens the command's own descriptor (of_standard_output); \
                      the unit tests still pin paths directly"
        )
    )]
    pub(crate) fn pin(path: &Path) -> Option<Self> {
        let path = path.to_path_buf();
        off_thread(move || {
            if !std::fs::symlink_metadata(&path).ok()?.is_file() {
                return None;
            }
            let file = OpenOptions::new().read(true).custom_flags(OPEN_FLAGS).open(&path).ok()?;
            file.metadata().ok()?.is_file().then_some(file)
        })
        .map(Self::held)
    }

    /// The standard output of the process `pid`, when it is the regular file
    /// at `path` (the file the agent's report named).
    ///
    /// On Linux the file is opened through the process's own descriptor 1
    /// (`/proc/<pid>/fd/1`), so what is opened is the file the command writes
    /// to, whatever the path names by then; it is kept only if the path still
    /// names that same file (device and inode). Elsewhere it is [`Self::pin`]
    /// of the path.
    pub(crate) fn of_standard_output(pid: u32, path: &Path) -> Option<Self> {
        #[cfg(target_os = "linux")]
        {
            let path = path.to_path_buf();
            let descriptor = PathBuf::from(format!("/proc/{pid}/fd/1"));
            off_thread(move || {
                let named = std::fs::symlink_metadata(&path).ok()?;
                // Checked before anything is opened: descriptor 1 is opened
                // only when it already is the named regular file (a stat of
                // the link's target opens nothing), so a terminal, FIFO,
                // pipe or device there is never opened by the recorder.
                let target = std::fs::metadata(&descriptor).ok()?;
                if !(named.is_file()
                    && target.is_file()
                    && target.dev() == named.dev()
                    && target.ino() == named.ino())
                {
                    return None;
                }
                let file = OpenOptions::new()
                    .read(true)
                    // `/proc/<pid>/fd/1` is itself a link to the file: it is
                    // followed on purpose, so not `O_NOFOLLOW` here.
                    .custom_flags(OPEN_FLAGS & !libc::O_NOFOLLOW)
                    .open(&descriptor)
                    .ok()?;
                // And again on what was opened: descriptor 1 may have been
                // pointed elsewhere in between.
                let opened = file.metadata().ok()?;
                (opened.is_file() && opened.dev() == named.dev() && opened.ino() == named.ino())
                    .then_some(file)
            })
            .map(Self::held)
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = pid;
            Self::pin(path)
        }
    }

    /// The last `max_lines` lines of the file and its size in bytes, reading
    /// at most [`OUTPUT_TAIL_BYTES`] from its end. `None` when it cannot be
    /// read.
    ///
    /// The first line of a read that starts inside the file is partial, so it
    /// is dropped. Bytes that are not UTF-8 are replaced; what the command
    /// wrote is data and the reader prints it inert.
    pub(crate) fn tail(&self, max_lines: usize) -> Option<(Vec<String>, u64)> {
        if self.stalled.load(Ordering::Relaxed) {
            return None;
        }
        let file = Arc::clone(&self.file);
        let read = off_thread(move || Self::read_tail(&file, max_lines));
        if read.is_none() && Arc::strong_count(&self.file) > 1 {
            // The reading thread still holds the file: it did not finish.
            self.stalled.store(true, Ordering::Relaxed);
        }
        read
    }

    /// [`Self::tail`]'s read, on the thread that may block.
    fn read_tail(file: &File, max_lines: usize) -> Option<(Vec<String>, u64)> {
        let size = file.metadata().ok()?.len();
        let start = size.saturating_sub(OUTPUT_TAIL_BYTES);
        let length = usize::try_from(size - start).ok()?;
        let mut bytes = vec![0_u8; length];
        let mut filled = 0;
        while filled < length {
            let offset = start + u64::try_from(filled).ok()?;
            match file.read_at(&mut bytes[filled..], offset) {
                Ok(0) => break,
                Ok(read) => filled += read,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => return None,
            }
        }
        bytes.truncate(filled);
        let text = String::from_utf8_lossy(&bytes);
        let mut lines: Vec<&str> = text.lines().collect();
        if start > 0 && !lines.is_empty() {
            lines.remove(0);
        }
        let skip = lines.len().saturating_sub(max_lines);
        Some((
            lines[skip..].iter().map(|line| (*line).to_string()).collect(),
            size,
        ))
    }
}

impl AgentOwned {
    /// Hold the tree rooted at `root_pid` where it stands, only while the pid
    /// still names the process that started at `start`, with the output file
    /// the agent named, if it is one.
    ///
    /// # Errors
    ///
    /// As [`TreeContainment::attach_expecting`]: the pid names no running
    /// process (or a zombie), another process than the one expected, or is
    /// not a legal root.
    pub(crate) fn attach(
        root_pid: u32,
        start: u64,
        output: Option<&Path>,
    ) -> Result<Self, crate::containment::ContainmentError> {
        let containment = TreeContainment::attach_expecting(root_pid, start)?;
        Ok(Self {
            output: output.and_then(|path| OutputFile::of_standard_output(root_pid, path)),
            containment,
        })
    }

    /// Whether no member of the tree runs any more. Every member, the root
    /// included, is checked by its identity, so a pid that now names another
    /// process does not count.
    pub(crate) fn has_ended(&self) -> bool {
        self.containment.members().is_empty()
    }

    /// Terminate the tree with the containment sequence. Returns the pids
    /// still alive afterwards (empty on success).
    pub(crate) fn terminate(&self) -> Vec<u32> {
        self.containment.terminate(DEFAULT_GRACEFUL_TIMEOUT, DEFAULT_FORCE_TIMEOUT)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    /// An operation on an output file that does not finish (a mount that
    /// stopped answering) is given up after FILE_IO_TIMEOUT: the caller —
    /// the recorder's monitor — gets no answer, not a hang.
    #[test]
    fn a_file_operation_that_does_not_finish_in_time_is_given_up() {
        let started = Instant::now();
        let answer = off_thread(|| {
            std::thread::sleep(FILE_IO_TIMEOUT * 5);
            Some(1)
        });
        assert_eq!(answer, None, "no answer from an operation that hung");
        assert!(
            started.elapsed() < FILE_IO_TIMEOUT * 2,
            "given up after the timeout: {:?}",
            started.elapsed()
        );
        // Vacuity guard: an operation that finishes is answered.
        assert_eq!(off_thread(|| Some(2)), Some(2));
    }

    /// Operations that never return hold their threads, and once
    /// MAX_FILE_OPERATIONS of them are outstanding no further one is started
    /// or waited for: a mount that stopped answering costs a bounded number
    /// of threads and no more waits. (nextest runs each test in a process of
    /// its own, so the count starts at zero here.)
    #[test]
    fn hung_file_operations_are_bounded_and_then_cost_no_wait() {
        let hang = FILE_IO_TIMEOUT * 3;
        let waiters: Vec<_> = (0..MAX_FILE_OPERATIONS)
            .map(|_| {
                std::thread::spawn(move || {
                    off_thread(move || {
                        std::thread::sleep(hang);
                        Some(0)
                    })
                })
            })
            .collect();
        for waiter in waiters {
            assert_eq!(
                waiter.join().expect("join"),
                None,
                "each hung operation times out"
            );
        }
        let started = Instant::now();
        assert_eq!(
            off_thread(|| Some(1)),
            None,
            "no operation starts while the bound is held"
        );
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "and none is waited for: {:?}",
            started.elapsed()
        );
        // Vacuity guard: once the hung threads finish, operations run again.
        let deadline = Instant::now() + hang * 2;
        while FILE_OPERATIONS.load(Ordering::Acquire) > 0 {
            assert!(Instant::now() < deadline, "the hung threads finish");
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(off_thread(|| Some(2)), Some(2));
    }

    fn scratch_file(name: &str, contents: &[u8]) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(name);
        let mut file = File::create(&path).expect("create");
        file.write_all(contents).expect("write");
        (dir, path)
    }

    #[test]
    fn a_tail_shows_the_last_lines_and_the_size() {
        let (_dir, path) = scratch_file("out", b"one\ntwo\nthree\n");
        let pinned = OutputFile::pin(&path).expect("a regular file");
        assert_eq!(
            pinned.tail(2),
            Some((vec!["two".to_string(), "three".to_string()], 14))
        );
    }

    #[test]
    fn a_tail_follows_what_is_written_after_registration() {
        let (_dir, path) = scratch_file("out", b"first\n");
        let pinned = OutputFile::pin(&path).expect("file");
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .expect("append")
            .write_all(b"second\n")
            .expect("write");
        assert_eq!(
            pinned.tail(10).map(|(lines, _)| lines),
            Some(vec!["first".to_string(), "second".to_string()])
        );
    }

    #[test]
    fn a_tail_of_a_long_file_reads_only_its_end_and_drops_the_partial_line() {
        let mut contents = Vec::new();
        for index in 0..20_000 {
            contents.extend_from_slice(format!("line {index:05}\n").as_bytes());
        }
        let (_dir, path) = scratch_file("out", &contents);
        let (lines, size) = OutputFile::pin(&path).expect("file").tail(usize::MAX).expect("tail");
        assert_eq!(size, contents.len() as u64);
        assert_eq!(lines.last().map(String::as_str), Some("line 19999"));
        assert!(
            lines.iter().all(|line| line.len() == "line 00000".len()),
            "no partial first line"
        );
        assert!(
            lines.len() as u64 * 11 <= OUTPUT_TAIL_BYTES,
            "read at most the tail"
        );
    }

    /// Whatever is put at the path later is never opened: the view stays the
    /// command's own file.
    #[test]
    fn a_file_put_at_the_same_path_later_is_not_shown() {
        let (_dir, path) = scratch_file("out", b"the command's output\n");
        let pinned = OutputFile::pin(&path).expect("file");
        let decoy = path.with_extension("decoy");
        std::fs::write(&decoy, b"someone else's file\n").expect("write decoy");
        std::fs::rename(&decoy, &path).expect("replace");
        assert_eq!(
            pinned.tail(10).map(|(lines, _)| lines),
            Some(vec!["the command's output".to_string()])
        );
    }

    /// A FIFO, a directory, a symbolic link or nothing at the path is not an
    /// output file, and checking a FIFO does not wait for a writer.
    #[test]
    fn only_a_regular_file_is_an_output_file_and_a_fifo_never_blocks() {
        let dir = tempfile::tempdir().expect("tempdir");
        let fifo = dir.path().join("fifo");
        let c_path = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).expect("path");
        // SAFETY: a valid NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0, "mkfifo");
        let started = Instant::now();
        assert!(OutputFile::pin(&fifo).is_none(), "a FIFO is refused");
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "without waiting"
        );
        let (_file_dir, real) = scratch_file("real", b"x\n");
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&real, &link).expect("symlink");
        assert!(
            OutputFile::pin(&link).is_none(),
            "a symbolic link is refused"
        );
        assert!(
            OutputFile::pin(dir.path()).is_none(),
            "a directory is refused"
        );
        assert!(OutputFile::pin(&dir.path().join("missing")).is_none());
    }
}
