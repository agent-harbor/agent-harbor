// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The terminal of a taken-over background process: a live PTY screen buffer
//! (readable, for `pty-snapshot`) and a writable master (for `send-keys`).
//!
//! When the Anti-Halting Monitor takes a hung foreground command over
//! (`auto_background`), the process keeps running attached to a PTY the
//! recorder allocates instead of to the agent's pipes
//! (`specs/Agent-Anti-Halting.md` § "Interactive Process Background
//! Management"). [`TerminalSession`] owns that PTY master: a background reader
//! feeds every byte the process writes into a `vt100` emulator so a snapshot
//! renders the terminal exactly as the process painted it, and writes from
//! [`TerminalSession::send`] reach the process's standard input.
//!
//! This module is Unix-only: a PTY master is a Unix file descriptor, and the
//! `vt100` screen it drives has no Windows ConPTY equivalent here yet.

#![cfg(unix)]

use std::io;
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use tracing::{debug, warn};

use crate::snapshot::PtySnapshot;

/// Default emulated terminal size when the caller does not know the real one.
pub const DEFAULT_COLS: u16 = 80;
/// Default emulated terminal rows.
pub const DEFAULT_ROWS: u16 = 24;

/// The emulated screen state behind a [`TerminalSession`], driven by the
/// process's PTY output.
struct ScreenState {
    parser: vt100::Parser,
}

/// A live view of a taken-over process's terminal, plus the write side for
/// injecting input.
///
/// Cloning is not provided: the session owns the PTY master and a reader
/// thread, both torn down on [`Drop`].
pub struct TerminalSession {
    /// The PTY master, written to by [`Self::send`].
    master: OwnedFd,
    /// The emulated screen, updated by the reader thread.
    screen: Arc<Mutex<ScreenState>>,
    /// Total bytes the process has written since takeover.
    total_bytes: Arc<AtomicU64>,
    /// Set on drop so the reader thread stops.
    stop: Arc<AtomicBool>,
    /// The reader thread handle, joined on drop.
    reader: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for TerminalSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TerminalSession")
            .field("master_fd", &self.master.as_raw_fd())
            .finish_non_exhaustive()
    }
}

impl TerminalSession {
    /// Take ownership of a PTY `master` and start emulating a `cols`×`rows`
    /// screen from the bytes the process writes to it.
    ///
    /// # Errors
    ///
    /// Returns the OS error if the master cannot be duplicated for the reader.
    pub fn new(master: OwnedFd, cols: u16, rows: u16) -> io::Result<Self> {
        let cols = cols.max(1);
        let rows = rows.max(1);
        // The reader reads from its own duplicate of the master so that
        // dropping the session (which closes `master`) never races a read in
        // progress on the same descriptor.
        let reader_fd = master.try_clone()?;
        let screen = Arc::new(Mutex::new(ScreenState {
            parser: vt100::Parser::new(rows, cols, 0),
        }));
        let total_bytes = Arc::new(AtomicU64::new(0));
        let stop = Arc::new(AtomicBool::new(false));

        let reader = {
            let screen = Arc::clone(&screen);
            let total_bytes = Arc::clone(&total_bytes);
            let stop = Arc::clone(&stop);
            std::thread::Builder::new()
                .name("ah-bg-pty-reader".to_string())
                .spawn(move || read_into_screen(reader_fd, &screen, &total_bytes, &stop))
                .map_err(io::Error::other)?
        };

        Ok(Self {
            master,
            screen,
            total_bytes,
            stop,
            reader: Some(reader),
        })
    }

    /// The raw PTY master fd, for the low-level [`crate::keys`] helpers.
    #[must_use]
    pub fn master_fd(&self) -> RawFd {
        self.master.as_raw_fd()
    }

    /// Write `bytes` to the process's terminal input.
    ///
    /// # Errors
    ///
    /// Returns the OS error if the write fails (for example, the process has
    /// exited and the slave side is gone).
    pub fn send(&self, bytes: &[u8]) -> io::Result<()> {
        let mut written = 0;
        while written < bytes.len() {
            // SAFETY: `self.master` is a live owned fd for the duration of the
            // borrow; `write(2)` with a valid fd, buffer and length.
            let n = unsafe {
                libc::write(
                    self.master.as_raw_fd(),
                    bytes[written..].as_ptr().cast::<libc::c_void>(),
                    bytes.len() - written,
                )
            };
            if n < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(err);
            }
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "PTY master accepted no bytes",
                ));
            }
            written += n as usize;
        }
        Ok(())
    }

    /// A snapshot of the current terminal screen, at most `max_lines` trailing
    /// non-empty lines.
    #[must_use]
    pub fn snapshot(&self, max_lines: usize) -> PtySnapshot {
        let total = self.total_bytes.load(Ordering::Relaxed);
        let state = match self.screen.lock() {
            Ok(state) => state,
            Err(poisoned) => poisoned.into_inner(),
        };
        let contents = state.parser.screen().contents();
        let mut lines: Vec<String> = contents.lines().map(str::to_string).collect();
        // Trim trailing blank lines so a snapshot of a mostly-empty screen is
        // the content, not a wall of padding.
        while lines.last().is_some_and(|line| line.trim_end().is_empty()) {
            lines.pop();
        }
        if lines.len() > max_lines {
            lines.drain(0..lines.len() - max_lines);
        }
        PtySnapshot::new(lines, total)
    }
}

impl Drop for TerminalSession {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(reader) = self.reader.take() {
            // The reader polls with a short timeout and checks `stop`, so this
            // joins within one poll interval.
            if reader.join().is_err() {
                warn!(
                    component = "ah-background-proc",
                    operation = "terminal_session_drop",
                    "the PTY reader thread panicked"
                );
            }
        }
    }
}

/// Reader-thread body: poll the master and feed readable bytes into the screen
/// emulator until the process closes it or the session is dropped.
fn read_into_screen(
    fd: OwnedFd,
    screen: &Arc<Mutex<ScreenState>>,
    total_bytes: &Arc<AtomicU64>,
    stop: &Arc<AtomicBool>,
) {
    let raw = fd.as_raw_fd();
    let mut buf = [0u8; 8192];
    while !stop.load(Ordering::Relaxed) {
        let mut pollfd = libc::pollfd {
            fd: raw,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: a single valid pollfd with a 100 ms timeout.
        let ready = unsafe { libc::poll(&mut pollfd, 1, 100) };
        if ready < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            debug!(
                component = "ah-background-proc",
                operation = "pty_reader",
                "poll on the PTY master failed: {err}"
            );
            return;
        }
        if ready == 0 {
            continue; // timeout: re-check the stop flag
        }
        if pollfd.revents & (libc::POLLIN | libc::POLLHUP) == 0 {
            // POLLERR / POLLNVAL without readable data: the master is unusable
            // and poll(2) would keep returning at once, so stop instead of
            // spinning until the session is dropped.
            if pollfd.revents & (libc::POLLERR | libc::POLLNVAL) != 0 {
                debug!(
                    component = "ah-background-proc",
                    operation = "pty_reader",
                    revents = pollfd.revents,
                    "the PTY master reported an error; stopping the reader"
                );
                return;
            }
            continue;
        }
        // SAFETY: `raw` is a live fd for the lifetime of `fd`; read into a
        // stack buffer of known length.
        let n = unsafe { libc::read(raw, buf.as_mut_ptr().cast::<libc::c_void>(), buf.len()) };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            // EIO is the normal "slave side closed" result on a PTY master.
            return;
        }
        if n == 0 {
            return; // EOF: the process closed its end
        }
        let data = &buf[..n as usize];
        total_bytes.fetch_add(n as u64, Ordering::Relaxed);
        match screen.lock() {
            Ok(mut state) => state.parser.process(data),
            Err(poisoned) => poisoned.into_inner().parser.process(data),
        }
    }
}
