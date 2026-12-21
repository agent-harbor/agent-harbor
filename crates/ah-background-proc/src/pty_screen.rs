// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The terminal of a taken-over background process: a live screen buffer
//! (readable, for `pty-snapshot`) and the process's input (for `send-keys`).
//!
//! When the Anti-Halting Monitor takes a hung foreground command over
//! (`auto_background`), the command keeps running on the I/O its relay's
//! keeper gave it instead of the agent's (`specs/Agent-Anti-Halting.md` §
//! "Interactive Process Background Management"; `ah-command-relay`), handed
//! to the recorder:
//!
//! * a **pseudo-terminal** — the agent ran the command on a terminal: the
//!   session owns its master ([`TerminalSession::new`]); what the process
//!   writes drives a `vt100` emulator, and [`TerminalSession::send_keys`]
//!   writes keystrokes to the master, whose line discipline turns Ctrl-C into
//!   `SIGINT` and Enter's carriage return into a newline as a terminal does;
//! * **pipes** (or socket pairs) — the agent gave pipes or a file: the session
//!   owns the write end of the process's standard input and the read ends of
//!   its outputs ([`TerminalSession::from_pipes`]). The outputs drive the
//!   same emulator (each newline read as a terminal's output processing
//!   would write it, so the screen shows lines, not a staircase), and since
//!   no line discipline sits between a pipe and the process,
//!   [`TerminalSession::send_keys`] does what a terminal's would: Enter writes
//!   a newline, Ctrl-C and Ctrl-Z send `SIGINT` and `SIGTSTP` to the process's
//!   group, Ctrl-D closes its input;
//! * a **controlling terminal and pipes** — a Claude Code command, which its
//!   harness gave pipes and a file, with the pseudo-terminal its keeper gave
//!   it as its controlling terminal only (`specs/Agent-Anti-Halting.md`
//!   AAH-AREQ9; [`TerminalSession::with_controlling_terminal`]): input goes
//!   to the terminal, where its `/dev/tty` prompt reads it, as on a terminal;
//!   the terminal and the pipe outputs drive one screen.
//!
//! This module is Unix-only: the descriptors are Unix file descriptors, and
//! the `vt100` screen they drive has no Windows ConPTY equivalent here yet.

#![cfg(unix)]

use std::io;
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use tracing::{debug, warn};

use crate::keys::{KeySegment, KeySequence, SpecialKey};
use crate::snapshot::PtySnapshot;

/// Default emulated terminal size when the caller does not know the real one.
pub const DEFAULT_COLS: u16 = 80;
/// Default emulated terminal rows.
pub const DEFAULT_ROWS: u16 = 24;

/// How many chunks of output a terminal watcher may have waiting before it
/// is dropped ([`TerminalSession::watch`]).
pub const WATCH_QUEUE_CHUNKS: usize = 256;

/// The emulated screen state behind a [`TerminalSession`], driven by the
/// process's output.
struct ScreenState {
    parser: vt100::Parser,
    /// Who follows the output as it is written ([`TerminalSession::watch`]).
    watchers: Vec<Watcher>,
    /// How many reader threads still read the process's output. At zero the
    /// terminal is closed: its watchers are let go, and no new one is taken.
    open_readers: usize,
}

/// One follower of a terminal's output.
struct Watcher {
    output: std::sync::mpsc::SyncSender<Vec<u8>>,
    /// Set when the follower is dropped for falling behind, so it can tell
    /// that from the terminal closing.
    lagged: Arc<AtomicBool>,
}

/// A follower of a terminal ([`TerminalSession::watch`]): the screen as it
/// was when the watch began, and every chunk the process wrote after it.
pub struct ScreenWatch {
    /// The terminal's width.
    pub cols: u16,
    /// The terminal's height.
    pub rows: u16,
    /// The escape sequences that repaint the screen as it was when the watch
    /// began: its visible contents, their attributes, the cursor and the
    /// input modes (not the scrollback).
    pub screen: Vec<u8>,
    /// Every chunk the process wrote after the screen, in order. It
    /// disconnects when the terminal closes (the process closed it, or the
    /// command was terminated or removed) or when the follower fell
    /// [`WATCH_QUEUE_CHUNKS`] behind ([`Self::lagged`]).
    pub output: std::sync::mpsc::Receiver<Vec<u8>>,
    lagged: Arc<AtomicBool>,
}

impl ScreenWatch {
    /// Whether [`Self::output`] disconnected because the follower fell
    /// behind, rather than because the terminal closed.
    #[must_use]
    pub fn lagged(&self) -> bool {
        self.lagged.load(Ordering::Acquire)
    }
}

impl std::fmt::Debug for ScreenWatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScreenWatch")
            .field("cols", &self.cols)
            .field("rows", &self.rows)
            .field("screen_bytes", &self.screen.len())
            .finish_non_exhaustive()
    }
}

/// Where a [`TerminalSession`]'s input goes.
enum Input {
    /// A pseudo-terminal master.
    Terminal(OwnedFd),
    /// The write end of the process's standard input (`None` once closed, or
    /// when the process's input was not relayed), and its process group.
    Pipes {
        stdin: Mutex<Option<OwnedFd>>,
        process_group: libc::pid_t,
    },
}

/// A live view of a taken-over process's terminal (or outputs), plus the write
/// side for injecting input.
///
/// Cloning is not provided: the session owns the descriptors and the reader
/// threads, all torn down on [`Drop`].
pub struct TerminalSession {
    /// The process's input.
    input: Input,
    /// The emulated screen, updated by the reader threads.
    screen: Arc<Mutex<ScreenState>>,
    /// Total bytes the process has written since takeover.
    total_bytes: Arc<AtomicU64>,
    /// Set on drop so the reader threads stop.
    stop: Arc<AtomicBool>,
    /// The reader thread handles, joined on drop.
    readers: Vec<JoinHandle<()>>,
    /// Descriptors the session keeps open and never uses: a command with a
    /// controlling terminal keeps its standard input pipe, so it reads no
    /// end-of-file there because the session took it over.
    _held: Vec<OwnedFd>,
}

impl std::fmt::Debug for TerminalSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut debug = f.debug_struct("TerminalSession");
        match &self.input {
            Input::Terminal(master) => debug.field("master_fd", &master.as_raw_fd()),
            Input::Pipes { process_group, .. } => debug.field("process_group", process_group),
        };
        debug.finish_non_exhaustive()
    }
}

impl TerminalSession {
    /// Take ownership of a PTY `master` and start emulating a `cols`×`rows`
    /// screen from the bytes the process writes to it.
    ///
    /// `prior_output` is what the process printed **before** the session took
    /// its terminal over (the bytes its relay already passed to the agent):
    /// the screen starts where the agent's view of it ended, so a snapshot
    /// shows the prompt the process is waiting at rather than a blank screen.
    ///
    /// # Errors
    ///
    /// Returns the OS error if the master cannot be duplicated for the reader.
    pub fn new(master: OwnedFd, cols: u16, rows: u16, prior_output: &[u8]) -> io::Result<Self> {
        // The reader reads from its own duplicate of the master so that
        // dropping the session (which closes `master`) never races a read in
        // progress on the same descriptor.
        let reader_fd = master.try_clone()?;
        Self::start(
            Input::Terminal(master),
            vec![(reader_fd, false)],
            cols,
            rows,
            prior_output,
            false,
            Vec::new(),
        )
    }

    /// Take ownership of a command that runs on pipes with `master`'s
    /// pseudo-terminal as its controlling terminal only: keys are written to
    /// the terminal (whose line discipline handles Enter and the signal keys,
    /// and where a `/dev/tty` prompt reads them), and both the terminal and
    /// the pipe `outputs` drive one `cols`×`rows` screen, which starts with
    /// `prior_output`. Unlike [`Self::from_pipes`], `prior_output` is already
    /// terminal output: the keeper wrote the pipes' newlines into it as a
    /// terminal does. `stdin`, the write end of the command's standard input,
    /// is kept open and never written.
    ///
    /// # Errors
    ///
    /// Returns the OS error if the master cannot be duplicated or a reader
    /// thread cannot be started.
    pub fn with_controlling_terminal(
        master: OwnedFd,
        stdin: Option<OwnedFd>,
        outputs: Vec<OwnedFd>,
        cols: u16,
        rows: u16,
        prior_output: &[u8],
    ) -> io::Result<Self> {
        let reader_fd = master.try_clone()?;
        let mut sources = vec![(reader_fd, false)];
        sources.extend(outputs.into_iter().map(|output| (output, true)));
        Self::start(
            Input::Terminal(master),
            sources,
            cols,
            rows,
            prior_output,
            false,
            stdin.into_iter().collect(),
        )
    }

    /// Take ownership of a pipe-backed process's I/O: `stdin`, the write end
    /// of its standard input (when it has one the session can write), and
    /// `outputs`, the read ends of its standard output and error; Ctrl-C and
    /// the other signal keys go to `process_group`. The outputs drive a
    /// `cols`×`rows` screen, which starts with `prior_output` (what the
    /// process printed before the takeover) on it, as [`Self::new`] describes.
    ///
    /// # Errors
    ///
    /// Returns the OS error if a reader thread cannot be started.
    pub fn from_pipes(
        stdin: Option<OwnedFd>,
        outputs: Vec<OwnedFd>,
        process_group: u32,
        cols: u16,
        rows: u16,
        prior_output: &[u8],
    ) -> io::Result<Self> {
        Self::start(
            Input::Pipes {
                stdin: Mutex::new(stdin),
                process_group: process_group as libc::pid_t,
            },
            outputs.into_iter().map(|output| (output, true)).collect(),
            cols,
            rows,
            prior_output,
            true,
            Vec::new(),
        )
    }

    /// Start a reader per `(descriptor, translate_newlines)`, with
    /// `prior_output` already on the screen (fed before any reader runs, so
    /// nothing the process writes can arrive ahead of it).
    fn start(
        input: Input,
        sources: Vec<(OwnedFd, bool)>,
        cols: u16,
        rows: u16,
        prior_output: &[u8],
        translate_prior: bool,
        held: Vec<OwnedFd>,
    ) -> io::Result<Self> {
        let cols = cols.max(1);
        let rows = rows.max(1);
        let mut parser = vt100::Parser::new(rows, cols, 0);
        let mut previous = 0u8;
        feed(&mut parser, prior_output, translate_prior, &mut previous);
        let screen = Arc::new(Mutex::new(ScreenState {
            parser,
            watchers: Vec::new(),
            open_readers: sources.len(),
        }));
        let total_bytes = Arc::new(AtomicU64::new(prior_output.len() as u64));
        let stop = Arc::new(AtomicBool::new(false));
        let mut session = Self {
            input,
            screen,
            total_bytes,
            stop,
            readers: Vec::new(),
            _held: held,
        };
        for (fd, translate) in sources {
            let screen = Arc::clone(&session.screen);
            let total_bytes = Arc::clone(&session.total_bytes);
            let stop = Arc::clone(&session.stop);
            let reader = std::thread::Builder::new()
                .name("ah-bg-pty-reader".to_string())
                .spawn(move || read_into_screen(fd, translate, &screen, &total_bytes, &stop))
                .map_err(io::Error::other)?;
            session.readers.push(reader);
        }
        Ok(session)
    }

    /// The raw PTY master fd, for the low-level [`crate::keys`] helpers;
    /// `None` for a pipe-backed process.
    #[must_use]
    pub fn master_fd(&self) -> Option<RawFd> {
        match &self.input {
            Input::Terminal(master) => Some(master.as_raw_fd()),
            Input::Pipes { .. } => None,
        }
    }

    /// Whether the process runs on a pseudo-terminal (rather than pipes).
    #[must_use]
    pub fn is_terminal(&self) -> bool {
        matches!(self.input, Input::Terminal(_))
    }

    /// Write `bytes` to the process's input: its terminal's master, or its
    /// standard input.
    ///
    /// # Errors
    ///
    /// Returns the OS error if the write fails (for example, the process has
    /// exited and the slave side is gone), or `BrokenPipe` when a pipe-backed
    /// process's input is closed.
    pub fn send(&self, bytes: &[u8]) -> io::Result<()> {
        match &self.input {
            Input::Terminal(master) => write_all(master.as_raw_fd(), bytes),
            Input::Pipes { stdin, .. } => {
                let stdin = stdin.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                match stdin.as_ref() {
                    Some(fd) => write_all(fd.as_raw_fd(), bytes),
                    None => Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "the process's standard input is closed",
                    )),
                }
            }
        }
    }

    /// Resize the pseudo-terminal and its emulated screen to `cols`×`rows`.
    ///
    /// Clamps dimensions to `1..=500` to prevent invalid `TIOCSWINSZ` sizes.
    /// For a pipe-backed process, updates only the emulated screen size.
    ///
    /// # Errors
    ///
    /// Returns the OS error if `ioctl(TIOCSWINSZ)` fails on the PTY master.
    pub fn resize(&self, cols: u16, rows: u16) -> io::Result<()> {
        let cols = cols.clamp(1, 500);
        let rows = rows.clamp(1, 500);
        if let Input::Terminal(master) = &self.input {
            let ws = libc::winsize {
                ws_row: rows,
                ws_col: cols,
                ws_xpixel: 0,
                ws_ypixel: 0,
            };
            // SAFETY: `master` is a valid PTY master fd owned by `self` and
            // `ws` is an initialized `libc::winsize` struct.
            let rc = unsafe { libc::ioctl(master.as_raw_fd(), libc::TIOCSWINSZ, &ws) };
            if rc != 0 {
                return Err(io::Error::last_os_error());
            }
        }
        let mut state = self.screen.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        state.parser.screen_mut().set_size(rows, cols);
        Ok(())
    }

    /// Type `keys`: on a terminal, their bytes (its line discipline does the
    /// rest); on pipes, what a terminal would have done with them (see the
    /// module documentation).
    ///
    /// # Errors
    ///
    /// As [`Self::send`], or the error of signalling the process group.
    pub fn send_keys(&self, keys: &KeySequence) -> io::Result<()> {
        let Input::Pipes {
            stdin,
            process_group,
        } = &self.input
        else {
            return self.send(&keys.to_bytes());
        };
        for segment in keys.segments() {
            match segment {
                KeySegment::Text(text) => self.send(text.as_bytes())?,
                KeySegment::Special(SpecialKey::Enter) => self.send(b"\n")?,
                KeySegment::Special(SpecialKey::Tab) => self.send(b"\t")?,
                KeySegment::Special(SpecialKey::Escape) => self.send(b"\x1b")?,
                KeySegment::Special(SpecialKey::CtrlC) => {
                    signal_group(*process_group, libc::SIGINT)?
                }
                KeySegment::Special(SpecialKey::CtrlZ) => {
                    signal_group(*process_group, libc::SIGTSTP)?;
                }
                KeySegment::Special(SpecialKey::CtrlD) => {
                    // End of input: the process reads end-of-file.
                    stdin.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
                }
            }
        }
        Ok(())
    }

    /// How many bytes the process has written to its screen (the prior output
    /// included): a counter that grows whenever the screen may have changed,
    /// and only after the screen shows the bytes it counts.
    #[must_use]
    pub fn total_bytes(&self) -> u64 {
        self.total_bytes.load(Ordering::Acquire)
    }

    /// The prompt the process waits on: the last non-empty line of its
    /// screen, if any.
    #[must_use]
    pub fn prompt_line(&self) -> Option<String> {
        self.snapshot(1).recent_output.pop()
    }

    /// Follow the terminal: its screen now, as escape sequences that repaint
    /// it, and every chunk the process writes from here on (the inbox card's
    /// PTY stream, `watch_terminal`). The screen and the start of the
    /// following are taken under the screen's lock, so no chunk is in both
    /// and none falls between them.
    ///
    /// `None` once the terminal has closed: the process closed its end, or
    /// the session is being dropped.
    #[must_use]
    pub fn watch(&self) -> Option<ScreenWatch> {
        let mut state = self.screen.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.open_readers == 0 || self.stop.load(Ordering::Relaxed) {
            return None;
        }
        let (rows, cols) = state.parser.screen().size();
        let screen = state.parser.screen().state_formatted();
        let (output, receiver) = std::sync::mpsc::sync_channel(WATCH_QUEUE_CHUNKS);
        let lagged = Arc::new(AtomicBool::new(false));
        state.watchers.push(Watcher {
            output,
            lagged: Arc::clone(&lagged),
        });
        Some(ScreenWatch {
            cols,
            rows,
            screen,
            output: receiver,
            lagged,
        })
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
        PtySnapshot::new(screen_lines(&state.parser, max_lines), total)
    }
}

/// The last at most `max_lines` non-empty lines of `bytes` as a `cols`-wide
/// terminal would show them (`translate_newlines`: the bytes are a pipe's,
/// whose newlines a terminal's output processing would have written as
/// carriage return + newline). What the `[AH-ANTI-HALT]` block quotes as the
/// command's last output.
#[must_use]
pub fn rendered_lines(
    bytes: &[u8],
    translate_newlines: bool,
    cols: u16,
    max_lines: usize,
) -> Vec<String> {
    let mut parser = vt100::Parser::new(DEFAULT_ROWS.max(max_lines as u16), cols.max(1), 0);
    let mut previous = 0u8;
    feed(&mut parser, bytes, translate_newlines, &mut previous);
    screen_lines(&parser, max_lines)
}

/// The screen's trailing non-empty lines, at most `max_lines`.
fn screen_lines(parser: &vt100::Parser, max_lines: usize) -> Vec<String> {
    let contents = parser.screen().contents();
    let mut lines: Vec<String> = contents.lines().map(str::to_string).collect();
    // Trim trailing blank lines so a snapshot of a mostly-empty screen is
    // the content, not a wall of padding.
    while lines.last().is_some_and(|line| line.trim_end().is_empty()) {
        lines.pop();
    }
    if lines.len() > max_lines {
        lines.drain(0..lines.len() - max_lines);
    }
    lines
}

/// Feed `data` to `parser`, writing each bare newline as carriage return +
/// newline when `translate_newlines` (`previous`: the last byte fed, so a
/// `\r\n` split across reads is not doubled).
fn feed(parser: &mut vt100::Parser, data: &[u8], translate_newlines: bool, previous: &mut u8) {
    if !translate_newlines {
        parser.process(data);
        return;
    }
    let mut translated = Vec::with_capacity(data.len() + data.len() / 16);
    for &byte in data {
        if byte == b'\n' && *previous != b'\r' {
            translated.push(b'\r');
        }
        translated.push(byte);
        *previous = byte;
    }
    parser.process(&translated);
}

/// Write all of `bytes` to `fd`.
fn write_all(fd: RawFd, bytes: &[u8]) -> io::Result<()> {
    let mut written = 0;
    while written < bytes.len() {
        // SAFETY: `fd` is a live descriptor owned by the caller for the
        // duration of the borrow; write(2) with a valid buffer and length.
        let n = unsafe {
            libc::write(
                fd,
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
                "the process's input accepted no bytes",
            ));
        }
        written += n as usize;
    }
    Ok(())
}

/// Send `signal` to the process group `group` (what a terminal's line
/// discipline does for its signal keys).
fn signal_group(group: libc::pid_t, signal: libc::c_int) -> io::Result<()> {
    // SAFETY: kill(2) on a process group.
    if unsafe { libc::kill(-group, signal) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

impl Drop for TerminalSession {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for reader in self.readers.drain(..) {
            // The readers poll with a short timeout and check `stop`, so this
            // joins within one poll interval.
            if reader.join().is_err() {
                warn!(
                    component = "ah-background-proc",
                    operation = "terminal_session_drop",
                    "a terminal reader thread panicked"
                );
            }
        }
    }
}

/// Reader-thread body: [`read_until_closed`], then, when this was the last
/// reader of the terminal, let its watchers go (their streams end).
fn read_into_screen(
    fd: OwnedFd,
    translate_newlines: bool,
    screen: &Arc<Mutex<ScreenState>>,
    total_bytes: &Arc<AtomicU64>,
    stop: &Arc<AtomicBool>,
) {
    read_until_closed(fd, translate_newlines, screen, total_bytes, stop);
    let mut state = screen.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    state.open_readers = state.open_readers.saturating_sub(1);
    if state.open_readers == 0 {
        state.watchers.clear();
    }
}

/// Poll a terminal master or an output pipe and feed readable bytes into the
/// screen emulator, and to the terminal's watchers, until the process closes
/// it or the session is dropped.
fn read_until_closed(
    fd: OwnedFd,
    translate_newlines: bool,
    screen: &Arc<Mutex<ScreenState>>,
    total_bytes: &Arc<AtomicU64>,
    stop: &Arc<AtomicBool>,
) {
    let raw = fd.as_raw_fd();
    let mut buf = [0u8; 8192];
    let mut previous = 0u8;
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
            // A descriptor handed over in non-blocking mode (the relay's
            // keeper made its ends non-blocking) may report readiness it no
            // longer has.
            if matches!(
                err.kind(),
                io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
            ) {
                continue;
            }
            // EIO is the normal "slave side closed" result on a PTY master.
            return;
        }
        if n == 0 {
            return; // EOF: the process closed its end
        }
        let data = &buf[..n as usize];
        {
            let mut state = screen.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            feed(&mut state.parser, data, translate_newlines, &mut previous);
            // Under the same lock as the screen, so a watch taken between two
            // reads starts exactly after the first. A follower whose queue is
            // full is let go rather than waited for: the reader never blocks
            // on a viewer.
            state.watchers.retain(|watcher| match watcher.output.try_send(data.to_vec()) {
                Ok(()) => true,
                Err(std::sync::mpsc::TrySendError::Full(_)) => {
                    watcher.lagged.store(true, Ordering::Release);
                    false
                }
                Err(std::sync::mpsc::TrySendError::Disconnected(_)) => false,
            });
        }
        // Counted only once the screen shows them (released to the
        // `Acquire` load of `TerminalSession::total_bytes`): the watchdog's
        // secret-prompt check renders a screen once per new count, so a count
        // ahead of the screen could hide a prompt printed in one write.
        total_bytes.fetch_add(n as u64, Ordering::Release);
    }
}
