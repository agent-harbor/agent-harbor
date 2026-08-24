// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AhPane - Terminal pane with PTY and terminal state management.
//!
//! Each pane manages its own pseudo-terminal (PTY) and maintains terminal state
//! using the vt100 parser. The pane handles:
//! - PTY lifecycle (spawn, write, resize, exit)
//! - Terminal state tracking for accurate rendering
//! - Input forwarding to the PTY
//! - Output capture and processing
//!
//! This module is fully functional on Unix. On other platforms, the pane can be
//! created and inspected but PTY operations (spawn, read, write) return errors.

#[cfg(all(unix, not(target_os = "linux")))]
use std::collections::HashMap;
#[cfg(unix)]
use std::ffi::{OsStr, OsString};
#[cfg(unix)]
use std::fs::File;
use std::io;
#[cfg(unix)]
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
#[cfg(unix)]
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
#[cfg(unix)]
use std::process::{Child, Command, Stdio};
#[cfg(unix)]
use std::sync::Arc;
#[cfg(unix)]
use std::time::{Duration, Instant};

use crate::terminal_state::{TermFeatures, TerminalState};
#[cfg(unix)]
use nix::pty::{Winsize, openpty};
#[cfg(unix)]
use nix::sys::signal::{self, Signal};
#[cfg(unix)]
use nix::unistd::{self, Pid};
#[cfg(all(unix, not(target_os = "linux")))]
use sysinfo::{Pid as SysPid, ProcessStatus, System};
use tokio::sync::mpsc;
use tracing::instrument;
#[cfg(unix)]
use tracing::{debug, info, warn};

use crate::layout::PaneId;

#[cfg(unix)]
const EXIT_OUTPUT_DRAIN_GRACE: Duration = Duration::from_millis(250);

/// Error type for pane operations
#[derive(thiserror::Error, Debug)]
pub enum PaneError {
    #[error("IO error: {0}")]
    Io(#[from] io::Error),

    #[error("PTY creation failed: {0}")]
    PtyCreation(String),

    #[error("Fork failed: {0}")]
    Fork(String),

    #[error("Exec failed: {0}")]
    Exec(String),

    #[cfg(unix)]
    #[error("Nix error: {0}")]
    Nix(#[from] nix::Error),

    #[error("Pane not running")]
    NotRunning,

    #[error("Channel send error")]
    ChannelSend,

    #[cfg(unix)]
    #[error("process tree did not terminate: {0}")]
    ProcessTermination(String),
}

#[cfg(unix)]
#[derive(Clone, Debug)]
struct ProcessIdentity {
    pid: Pid,
    start_time: u64,
    depth: usize,
    #[cfg(target_os = "linux")]
    pidfd: Result<
        Arc<ah_proc_contain::linux::pidfd::PidFd>,
        ah_proc_contain::linux::pidfd::PidFdError,
    >,
}

#[cfg(unix)]
fn process_identity(pid: Pid, start_time: u64, depth: usize) -> ProcessIdentity {
    ProcessIdentity {
        pid,
        start_time,
        depth,
        #[cfg(target_os = "linux")]
        pidfd: ah_proc_contain::linux::pidfd::PidFd::open(pid.as_raw() as u32).map(Arc::new),
    }
}

#[cfg(target_os = "linux")]
#[derive(Clone, Copy)]
struct LinuxProcessSnapshot {
    start_time: u64,
    state: u8,
}

#[cfg(target_os = "linux")]
fn linux_process_snapshot(pid: Pid) -> io::Result<LinuxProcessSnapshot> {
    let stat = std::fs::read(format!("/proc/{}/stat", pid.as_raw()))?;
    let close = stat
        .windows(2)
        .rposition(|window| window == b") ")
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "malformed /proc stat"))?;
    let fields = std::str::from_utf8(&stat[close + 2..])
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?
        .split_ascii_whitespace()
        .collect::<Vec<_>>();
    if fields.len() < 20 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "truncated /proc stat",
        ));
    }
    Ok(LinuxProcessSnapshot {
        state: fields[0].as_bytes()[0],
        start_time: fields[19]
            .parse()
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?,
    })
}

#[cfg(unix)]
fn snapshot_process_tree(root: Pid) -> Vec<ProcessIdentity> {
    #[cfg(target_os = "linux")]
    {
        let mut identities = Vec::new();
        let mut pending = vec![(root, 0usize)];
        while let Some((pid, depth)) = pending.pop() {
            if identities.iter().any(|identity: &ProcessIdentity| identity.pid == pid) {
                continue;
            }
            let Ok(snapshot) = linux_process_snapshot(pid) else {
                continue;
            };
            identities.push(process_identity(pid, snapshot.start_time, depth));
            let children = std::fs::read_to_string(format!(
                "/proc/{pid}/task/{pid}/children",
                pid = pid.as_raw()
            ))
            .unwrap_or_default();
            for child in children.split_ascii_whitespace() {
                let Ok(child) = child.parse::<i32>() else {
                    continue;
                };
                pending.push((Pid::from_raw(child), depth + 1));
            }
        }
        identities.sort_by_key(|identity| std::cmp::Reverse(identity.depth));
        identities
    }

    #[cfg(not(target_os = "linux"))]
    {
        let system = System::new_all();
        let root_sys = SysPid::from_u32(root.as_raw() as u32);
        let Some(root_process) = system.process(root_sys) else {
            return Vec::new();
        };

        let mut depths = HashMap::from([(root_sys, 0usize)]);
        loop {
            let mut found = false;
            for (pid, process) in system.processes() {
                if depths.contains_key(pid) {
                    continue;
                }
                let Some(parent) = process.parent() else {
                    continue;
                };
                let Some(parent_depth) = depths.get(&parent).copied() else {
                    continue;
                };
                depths.insert(*pid, parent_depth + 1);
                found = true;
            }
            if !found {
                break;
            }
        }

        let mut identities = depths
            .into_iter()
            .filter_map(|(pid, depth)| {
                let process = system.process(pid)?;
                Some(process_identity(
                    Pid::from_raw(i32::try_from(pid.as_u32()).ok()?),
                    process.start_time(),
                    depth,
                ))
            })
            .collect::<Vec<_>>();
        identities.sort_by_key(|identity| std::cmp::Reverse(identity.depth));

        if !identities.iter().any(|identity| identity.pid == root) {
            identities.push(process_identity(root, root_process.start_time(), 0));
        }
        identities
    }
}

#[cfg(unix)]
fn surviving_processes(identities: &[ProcessIdentity]) -> Vec<ProcessIdentity> {
    #[cfg(target_os = "linux")]
    {
        identities
            .iter()
            .filter(|identity| process_identity_is_current(identity))
            .cloned()
            .collect()
    }

    #[cfg(not(target_os = "linux"))]
    {
        let system = System::new_all();
        identities
            .iter()
            .filter(|identity| process_identity_is_current(&system, identity))
            .cloned()
            .collect()
    }
}

#[cfg(target_os = "linux")]
fn process_identity_is_current(identity: &ProcessIdentity) -> bool {
    let raw_pid = identity.pid.as_raw();
    raw_pid > 1
        && raw_pid != unistd::getpid().as_raw()
        && linux_process_snapshot(identity.pid).is_ok_and(|snapshot| {
            snapshot.start_time == identity.start_time && !matches!(snapshot.state, b'X' | b'Z')
        })
}

#[cfg(all(unix, not(target_os = "linux")))]
fn process_identity_is_current(system: &System, identity: &ProcessIdentity) -> bool {
    let raw_pid = identity.pid.as_raw();
    if raw_pid <= 1 || raw_pid == unistd::getpid().as_raw() {
        return false;
    }
    system.process(SysPid::from_u32(raw_pid as u32)).is_some_and(|process| {
        process.start_time() == identity.start_time && process.status() != ProcessStatus::Zombie
    })
}

#[cfg(unix)]
fn signal_process_identity(identity: &ProcessIdentity, signal_kind: Signal) -> bool {
    let raw_pid = identity.pid.as_raw();
    if raw_pid <= 1 || raw_pid == unistd::getpid().as_raw() {
        return false;
    }

    // On Linux, the snapshot retains a stable kernel reference across every
    // later identity check and signal delivery. A PID reused after capture can
    // therefore never redirect the signal to the replacement process.
    #[cfg(target_os = "linux")]
    {
        use ah_proc_contain::linux::pidfd::PidFdError;

        match &identity.pidfd {
            Ok(pidfd) => {
                return process_identity_is_current(identity)
                    && pidfd.send_signal(signal_kind as i32).is_ok();
            }
            Err(PidFdError::NotSupported) => {}
            Err(_) => return false,
        }
    }

    // Other Unix kernels do not offer a portable pidfd equivalent. Refresh
    // identity immediately before the positive-PID signal so a stale snapshot
    // is never knowingly applied to a replacement process.
    #[cfg(not(target_os = "linux"))]
    {
        let system = System::new_all();
        process_identity_is_current(&system, identity)
            && signal::kill(identity.pid, signal_kind).is_ok()
    }

    #[cfg(target_os = "linux")]
    false
}

#[cfg(unix)]
fn send_tree_signal(identities: &[ProcessIdentity], signal_kind: Signal) {
    // Never retain or signal a negative process-group ID here. A pane can remain
    // open after its leader exits, at which point that numeric group can be
    // reused. Every signal is instead tied to the process identity captured
    // while the owned child was still alive.
    for identity in identities {
        let _ = signal_process_identity(identity, signal_kind);
    }
}

/// State of the pane's child process
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaneState {
    /// Process is running
    Running,
    /// Process exited with a code
    Exited(i32),
    /// Process was killed by a signal
    Signaled(i32),
    /// Pane has not been spawned yet
    NotStarted,
}

/// A terminal pane with its own PTY and terminal state
pub struct AhPane {
    /// Unique identifier for this pane
    pub id: PaneId,

    /// Terminal state for rendering (vt100 wrapper)
    terminal_state: TerminalState,

    /// Master PTY file descriptor for reading/writing
    #[cfg(unix)]
    master_fd: Option<OwnedFd>,

    /// Owned child process handle. Retaining the handle makes every exit path
    /// reapable without recreating ownership from a numeric PID.
    #[cfg(unix)]
    child: Option<Child>,

    /// The PTY reached EOF (or the platform's equivalent EIO condition).
    #[cfg(unix)]
    pty_closed: bool,

    /// Child exit and final PTY delivery are independent kernel events. Keep
    /// draining for a bounded interval after reaping the child.
    #[cfg(unix)]
    exit_output_deadline: Option<Instant>,

    /// Current state of the pane
    state: PaneState,

    /// Title of the pane (may be set by OSC escape sequences)
    title: String,

    /// Current working directory
    cwd: Option<String>,

    /// Terminal dimensions
    cols: u16,
    rows: u16,

    /// Channel sender for writing to the PTY (used by async writer task)
    /// TODO: Implement async writer task for non-blocking PTY writes
    _write_tx: Option<mpsc::UnboundedSender<Vec<u8>>>,
}

impl AhPane {
    /// Create a new pane with the given dimensions
    pub fn new(id: PaneId, cols: u16, rows: u16) -> Self {
        let terminal_state = TerminalState::new(rows, cols);

        Self {
            id,
            terminal_state,
            #[cfg(unix)]
            master_fd: None,
            #[cfg(unix)]
            child: None,
            #[cfg(unix)]
            pty_closed: true,
            #[cfg(unix)]
            exit_output_deadline: None,
            state: PaneState::NotStarted,
            title: String::new(),
            cwd: None,
            cols,
            rows,
            _write_tx: None,
        }
    }

    /// Get the pane ID
    pub fn id(&self) -> &PaneId {
        &self.id
    }

    /// Get the current state of the pane
    pub fn state(&self) -> PaneState {
        self.state
    }

    /// Get the pane title
    pub fn title(&self) -> &str {
        &self.title
    }

    /// Set the pane title
    pub fn set_title(&mut self, title: String) {
        self.title = title;
    }

    /// Get the current working directory
    pub fn cwd(&self) -> Option<&str> {
        self.cwd.as_deref()
    }

    /// Get the terminal dimensions
    pub fn dimensions(&self) -> (u16, u16) {
        (self.cols, self.rows)
    }

    /// Get access to the terminal state for rendering
    pub fn terminal_state(&self) -> &TerminalState {
        &self.terminal_state
    }

    /// Get mutable access to the terminal state
    pub fn terminal_state_mut(&mut self) -> &mut TerminalState {
        &mut self.terminal_state
    }

    /// Get the terminal features (mouse mode, etc.)
    pub fn term_features(&self) -> TermFeatures {
        self.terminal_state.term_features()
    }

    /// Get the raw file descriptor for the master PTY (for polling)
    #[cfg(unix)]
    pub fn master_fd(&self) -> Option<RawFd> {
        self.master_fd.as_ref().map(|fd| fd.as_raw_fd())
    }

    /// Whether this pane currently owns a PTY master to read from.
    ///
    /// The descriptor itself (`master_fd`) is a Unix concept and only compiles
    /// there, so callers that merely need "is there anything to drain" must ask
    /// this instead — otherwise they build on Unix and fail to compile on
    /// Windows. Non-Unix panes never spawn a PTY, so this is always false there.
    pub fn has_pty(&self) -> bool {
        #[cfg(unix)]
        {
            self.master_fd.is_some()
        }
        #[cfg(not(unix))]
        {
            false
        }
    }

    /// Check if the pane process is running
    pub fn is_running(&self) -> bool {
        self.state == PaneState::Running
    }

    /// Send a key event to the pane
    pub fn send_key(&mut self, key: &crossterm::event::KeyEvent) -> Result<(), PaneError> {
        use crossterm::event::{KeyCode, KeyModifiers};

        let mut bytes = Vec::new();

        // Handle special keys and modifiers
        match key.code {
            KeyCode::Char(c) => {
                if key.modifiers.contains(KeyModifiers::CONTROL) {
                    // Ctrl+A through Ctrl+Z
                    if c.is_ascii_alphabetic() {
                        let ctrl_char = (c.to_ascii_lowercase() as u8) - b'a' + 1;
                        bytes.push(ctrl_char);
                    }
                } else if key.modifiers.contains(KeyModifiers::ALT) {
                    // Alt/Meta prefix
                    bytes.push(0x1b);
                    bytes.push(c as u8);
                } else {
                    // Regular character (might be multi-byte UTF-8)
                    let mut buf = [0u8; 4];
                    let s = c.encode_utf8(&mut buf);
                    bytes.extend_from_slice(s.as_bytes());
                }
            }
            KeyCode::Enter => bytes.push(b'\r'),
            KeyCode::Tab => bytes.push(b'\t'),
            KeyCode::Backspace => bytes.push(0x7f), // DEL
            KeyCode::Esc => bytes.push(0x1b),
            KeyCode::Up => bytes.extend_from_slice(b"\x1b[A"),
            KeyCode::Down => bytes.extend_from_slice(b"\x1b[B"),
            KeyCode::Right => bytes.extend_from_slice(b"\x1b[C"),
            KeyCode::Left => bytes.extend_from_slice(b"\x1b[D"),
            KeyCode::Home => bytes.extend_from_slice(b"\x1b[H"),
            KeyCode::End => bytes.extend_from_slice(b"\x1b[F"),
            KeyCode::PageUp => bytes.extend_from_slice(b"\x1b[5~"),
            KeyCode::PageDown => bytes.extend_from_slice(b"\x1b[6~"),
            KeyCode::Insert => bytes.extend_from_slice(b"\x1b[2~"),
            KeyCode::Delete => bytes.extend_from_slice(b"\x1b[3~"),
            KeyCode::F(n) => {
                // Function keys F1-F12
                let seq = match n {
                    1 => b"\x1bOP".as_slice(),
                    2 => b"\x1bOQ",
                    3 => b"\x1bOR",
                    4 => b"\x1bOS",
                    5 => b"\x1b[15~",
                    6 => b"\x1b[17~",
                    7 => b"\x1b[18~",
                    8 => b"\x1b[19~",
                    9 => b"\x1b[20~",
                    10 => b"\x1b[21~",
                    11 => b"\x1b[23~",
                    12 => b"\x1b[24~",
                    _ => return Ok(()),
                };
                bytes.extend_from_slice(seq);
            }
            _ => return Ok(()), // Ignore other keys
        }

        if !bytes.is_empty() {
            self.write(&bytes)?;
        }

        Ok(())
    }

    /// Resize the pane
    #[instrument(skip(self), fields(pane_id = %self.id))]
    pub fn resize(&mut self, cols: u16, rows: u16) -> Result<(), PaneError> {
        if cols == self.cols && rows == self.rows {
            return Ok(());
        }

        self.cols = cols;
        self.rows = rows;

        // Resize the terminal state
        self.terminal_state.resize(cols, rows);

        #[cfg(unix)]
        self.resize_pty(cols, rows);

        Ok(())
    }
}

// ── Unix-specific PTY operations ──────────────────────────────────────────────
#[cfg(unix)]
impl AhPane {
    /// Spawn a shell or command in this pane
    ///
    /// # Arguments
    /// * `command` - Optional command to run. If None, spawns the user's default shell.
    /// * `cwd` - Optional working directory for the command
    /// * `env` - Optional additional environment variables
    #[instrument(skip(self, env), fields(pane_id = %self.id))]
    pub fn spawn(
        &mut self,
        command: Option<&str>,
        cwd: Option<&Path>,
        env: Option<&[(&str, &str)]>,
    ) -> Result<(), PaneError> {
        let shell = std::env::var_os("SHELL").unwrap_or_else(|| OsString::from("/bin/sh"));
        let mut process = Command::new(shell);
        if let Some(command) = command {
            process.arg("-c").arg(command);
        }
        self.spawn_process(process, cwd, env)
    }

    /// Spawn an executable and argument vector directly in this pane.
    ///
    /// Unlike [`Self::spawn`], this method never asks a shell to reinterpret the
    /// arguments. Use it when arguments contain workspace-controlled values such
    /// as file names.
    pub fn spawn_argv(
        &mut self,
        program: &OsStr,
        args: &[OsString],
        cwd: Option<&Path>,
        env: Option<&[(&str, &str)]>,
    ) -> Result<(), PaneError> {
        let mut process = Command::new(program);
        process.args(args);
        self.spawn_process(process, cwd, env)
    }

    fn spawn_process(
        &mut self,
        mut process: Command,
        cwd: Option<&Path>,
        env: Option<&[(&str, &str)]>,
    ) -> Result<(), PaneError> {
        info!(?process, "Spawning process in pane");

        let winsize = Winsize {
            ws_row: self.rows,
            ws_col: self.cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let pty_result =
            openpty(Some(&winsize), None).map_err(|e| PaneError::PtyCreation(e.to_string()))?;
        let master_fd = pty_result.master;
        let master_raw_fd = master_fd.as_raw_fd();

        // The parent-only master must not leak into this or any later child.
        // An inherited master keeps the PTY alive after every slave closes and
        // prevents the compositor from observing completion.
        // SAFETY: `master_raw_fd` is the valid descriptor returned by openpty.
        let descriptor_flags = unsafe { libc::fcntl(master_raw_fd, libc::F_GETFD) };
        if descriptor_flags < 0 {
            return Err(PaneError::Io(io::Error::last_os_error()));
        }
        // SAFETY: the descriptor remains open and FD_CLOEXEC is a valid F_SETFD
        // flag combined with the descriptor's existing flags.
        if unsafe {
            libc::fcntl(
                master_raw_fd,
                libc::F_SETFD,
                descriptor_flags | libc::FD_CLOEXEC,
            )
        } < 0
        {
            return Err(PaneError::Io(io::Error::last_os_error()));
        }

        // A blocking master would freeze the render loop whenever a live child
        // has no pending output. Configure it before spawning so an fcntl error
        // cannot leave an unowned child behind.
        // SAFETY: `master_raw_fd` is the valid descriptor returned by openpty.
        let flags = unsafe { libc::fcntl(master_raw_fd, libc::F_GETFL) };
        if flags < 0 {
            return Err(PaneError::Io(io::Error::last_os_error()));
        }
        // SAFETY: `master_raw_fd` remains open and `flags | O_NONBLOCK` is a
        // valid F_SETFL value derived from its current flags.
        if unsafe { libc::fcntl(master_raw_fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
            return Err(PaneError::Io(io::Error::last_os_error()));
        }

        if let Some(cwd) = cwd {
            process.current_dir(cwd);
        }
        if let Some(env) = env {
            process.envs(env.iter().copied());
        }
        process.env("TERM", "xterm-256color");

        let slave_file = File::from(pty_result.slave);
        let slave_stdin = slave_file.try_clone()?;
        let slave_stdout = slave_file.try_clone()?;
        process
            .stdin(Stdio::from(slave_stdin))
            .stdout(Stdio::from(slave_stdout))
            .stderr(Stdio::from(slave_file));

        // `Command` prepares argv, environment, cwd, and stdio before fork. The
        // only child-side callback is this async-signal-safe session/TTY setup;
        // doing Rust allocation or environment mutation after a raw fork can
        // deadlock when another thread held the corresponding runtime lock.
        // SAFETY: pre_exec is restricted to libc calls documented as safe in
        // the post-fork child. Stdin has already been connected to the PTY slave.
        unsafe {
            process.pre_exec(|| {
                if libc::setsid() < 0 {
                    return Err(io::Error::last_os_error());
                }
                if libc::ioctl(libc::STDIN_FILENO, libc::TIOCSCTTY as _, 0) < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }

        let child = process.spawn()?;
        let pid = child.id();
        self.child = Some(child);
        self.master_fd = Some(master_fd);
        self.pty_closed = false;
        self.exit_output_deadline = None;
        self.state = PaneState::Running;
        self.cwd = cwd.map(|path| path.to_string_lossy().into_owned());
        self.terminal_state.set_write_reply(Arc::new(move |data| {
            // SAFETY: the callback is owned by the pane's terminal state and the
            // pane retains the corresponding master descriptor for its lifetime.
            unsafe {
                libc::write(
                    master_raw_fd,
                    data.as_ptr() as *const libc::c_void,
                    data.len(),
                );
            }
        }));

        debug!(pid, "Child process spawned");
        Ok(())
    }

    /// Read available data from the PTY and process it through the terminal state
    ///
    /// Returns the number of bytes read, or 0 if no data is available.
    pub fn read_and_process(&mut self) -> Result<usize, PaneError> {
        let master_fd = self.master_fd.as_ref().ok_or(PaneError::NotRunning)?;

        let mut buf = [0u8; 4096];

        // Use non-blocking read
        let fd = master_fd.as_raw_fd();
        // SAFETY: We're reading from a valid file descriptor into a valid buffer
        let n = unsafe { libc::read(fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };

        if n < 0 {
            let errno = io::Error::last_os_error();
            if errno.kind() == io::ErrorKind::WouldBlock {
                return Ok(0);
            }
            // Linux reports EIO after the final PTY slave closes; other Unix
            // systems generally report EOF. Both mean output is fully drained.
            if errno.raw_os_error() == Some(libc::EIO) {
                self.close_master_pty();
                self.check_child_status();
                return Ok(0);
            }
            return Err(PaneError::Io(errno));
        }

        if n == 0 {
            self.close_master_pty();
            self.check_child_status();
            return Ok(0);
        }

        let bytes_read = n as usize;
        self.terminal_state.process_data(&buf[..bytes_read]);

        Ok(bytes_read)
    }

    /// Write data to the PTY (input to the child process)
    pub fn write(&mut self, data: &[u8]) -> Result<usize, PaneError> {
        let master_fd = self.master_fd.as_ref().ok_or(PaneError::NotRunning)?;

        let fd = master_fd.as_raw_fd();
        // SAFETY: We're writing to a valid file descriptor from a valid buffer
        let n = unsafe { libc::write(fd, data.as_ptr() as *const libc::c_void, data.len()) };

        if n < 0 {
            return Err(PaneError::Io(io::Error::last_os_error()));
        }

        Ok(n as usize)
    }

    /// Resize the PTY and signal the child process
    fn resize_pty(&mut self, cols: u16, rows: u16) {
        // Send SIGWINCH to the child process and resize the PTY
        if let (Some(master_fd), Some(pid)) = (&self.master_fd, self.child_pid()) {
            let winsize = Winsize {
                ws_row: rows,
                ws_col: cols,
                ws_xpixel: 0,
                ws_ypixel: 0,
            };

            // SAFETY: TIOCSWINSZ is a valid ioctl for setting window size
            let result = unsafe {
                libc::ioctl(
                    master_fd.as_raw_fd(),
                    libc::TIOCSWINSZ as _,
                    &winsize as *const Winsize,
                )
            };

            if result < 0 {
                warn!("Failed to set window size via ioctl");
            }

            // Send SIGWINCH to notify the child of the resize
            signal::kill(pid, Signal::SIGWINCH).ok();

            debug!(cols, rows, "Pane resized");
        }
    }

    /// Check and update the child process status
    pub fn check_child_status(&mut self) {
        let Some(child) = self.child.as_mut() else {
            return;
        };
        let pid = child.id();
        match child.try_wait() {
            Ok(Some(status)) => {
                self.state = match (status.code(), status.signal()) {
                    (Some(code), _) => PaneState::Exited(code),
                    (None, Some(signal)) => PaneState::Signaled(signal),
                    (None, None) => PaneState::Exited(0),
                };
                info!(pid, ?status, "Child process exited");
                self.child = None;
                self.exit_output_deadline = Some(Instant::now() + EXIT_OUTPUT_DRAIN_GRACE);
            }
            Ok(None) => {}
            Err(error) if error.raw_os_error() == Some(libc::ECHILD) => {
                self.state = PaneState::Exited(0);
                self.child = None;
                self.exit_output_deadline = Some(Instant::now() + EXIT_OUTPUT_DRAIN_GRACE);
            }
            Err(error) => warn!(pid, %error, "Failed to query pane child status"),
        }
    }

    fn child_pid(&self) -> Option<Pid> {
        self.child.as_ref().map(|child| Pid::from_raw(child.id() as i32))
    }

    /// Whether an exited pane has delivered all available PTY output and can
    /// be removed. Calling this after the grace interval closes the descriptor
    /// and invalidates the terminal reply callback before the fd can be reused.
    pub fn output_drain_complete(&mut self) -> bool {
        if self.is_running() {
            return false;
        }
        let deadline_elapsed =
            self.exit_output_deadline.is_none_or(|deadline| Instant::now() >= deadline);
        if self.pty_closed || deadline_elapsed {
            self.close_master_pty();
            return true;
        }
        false
    }

    fn close_master_pty(&mut self) {
        // The parser may issue replies while consuming terminal queries. Clear
        // its raw-fd callback before closing so a later parse cannot write into
        // an unrelated file that reused the descriptor number.
        self.terminal_state.set_write_reply(Arc::new(|_| {}));
        self.master_fd = None;
        self.pty_closed = true;
    }

    /// Kill the child process
    pub fn kill(&mut self) -> Result<(), PaneError> {
        let Some(root_pid) = self.child_pid() else {
            return Ok(());
        };

        // Capture descendants while the root still owns them. Once the editor
        // exits, daemonized helpers are reparented and can no longer be found by
        // walking the root's process tree.
        let identities = snapshot_process_tree(root_pid);
        self.close_master_pty();
        send_tree_signal(&identities, Signal::SIGTERM);

        let graceful_deadline = Instant::now() + Duration::from_secs(1);
        let mut survivors;
        loop {
            self.check_child_status();
            survivors = surviving_processes(&identities);
            if survivors.is_empty() || Instant::now() >= graceful_deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        if !survivors.is_empty() {
            send_tree_signal(&survivors, Signal::SIGKILL);
            let force_deadline = Instant::now() + Duration::from_secs(1);
            loop {
                self.check_child_status();
                survivors = surviving_processes(&survivors);
                if survivors.is_empty() || Instant::now() >= force_deadline {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }

        // A SIGKILLed direct child still needs waitpid. Polling above gives the
        // kernel a bounded window to publish the exit; this final call performs
        // the reap and updates pane state.
        self.check_child_status();
        if survivors.is_empty() && self.child.is_none() {
            return Ok(());
        }

        let mut remaining =
            survivors.iter().map(|identity| identity.pid.as_raw()).collect::<Vec<_>>();
        if self.child.is_some() && !remaining.contains(&root_pid.as_raw()) {
            remaining.push(root_pid.as_raw());
        }
        Err(PaneError::ProcessTermination(format!(
            "root pid {} left pids {remaining:?} after TERM/KILL escalation",
            root_pid.as_raw()
        )))
    }
}

#[cfg(unix)]
impl Drop for AhPane {
    fn drop(&mut self) {
        // Try to gracefully terminate the child process
        if self.child.is_some() {
            if let Err(error) = self.kill() {
                warn!(%error, pane_id = %self.id, "Failed to terminate pane process tree during drop");
            }
        }
    }
}

// ── Non-Unix stubs ────────────────────────────────────────────────────────────
#[cfg(not(unix))]
impl AhPane {
    /// Spawn is not supported on this platform.
    pub fn spawn(
        &mut self,
        _command: Option<&str>,
        _cwd: Option<&Path>,
        _env: Option<&[(&str, &str)]>,
    ) -> Result<(), PaneError> {
        Err(PaneError::PtyCreation(
            "PTY operations are not supported on this platform".to_string(),
        ))
    }

    /// Direct argv spawning is not supported on this platform.
    pub fn spawn_argv(
        &mut self,
        _program: &std::ffi::OsStr,
        _args: &[std::ffi::OsString],
        _cwd: Option<&Path>,
        _env: Option<&[(&str, &str)]>,
    ) -> Result<(), PaneError> {
        Err(PaneError::PtyCreation(
            "PTY operations are not supported on this platform".to_string(),
        ))
    }

    /// Read is not supported on this platform.
    pub fn read_and_process(&mut self) -> Result<usize, PaneError> {
        Err(PaneError::NotRunning)
    }

    /// Write is not supported on this platform.
    pub fn write(&mut self, _data: &[u8]) -> Result<usize, PaneError> {
        Err(PaneError::NotRunning)
    }

    /// No-op on non-Unix platforms.
    pub fn check_child_status(&mut self) {}

    /// Non-Unix panes never own a live PTY.
    pub fn output_drain_complete(&mut self) -> bool {
        true
    }

    /// No-op on non-Unix platforms.
    pub fn kill(&mut self) -> Result<(), PaneError> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn process_test_log(name: &str) -> (std::fs::File, std::path::PathBuf) {
        use std::io::Write as _;

        let directory =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/test-logs/ah-mux-ah/pane");
        std::fs::create_dir_all(&directory).expect("create pane test log directory");
        let path = directory.join(format!("{name}-{}.log", uuid::Uuid::new_v4()));
        let mut log = std::fs::File::create(&path).expect("create process identity test log");
        writeln!(log, "test={name}").expect("initialize process identity test log");
        (log, path)
    }

    #[cfg(unix)]
    fn test_log_size(log: &std::fs::File) -> u64 {
        log.metadata().map(|metadata| metadata.len()).unwrap_or(0)
    }

    /// Verifies pane creation with correct initial state
    #[test]
    fn test_pane_creation() {
        let pane = AhPane::new("test-pane".to_string(), 80, 24);

        assert_eq!(pane.id(), "test-pane");
        assert_eq!(pane.state(), PaneState::NotStarted);
        assert_eq!(pane.dimensions(), (80, 24));
        assert!(!pane.is_running());
    }

    /// `has_pty()` is false before anything is spawned, on every platform.
    ///
    /// This function's `#[cfg(unix)]` arm was written on Windows and had never
    /// been COMPILED, let alone run: nothing referenced it from a test, so a
    /// Windows-only contributor could not tell whether `self.master_fd` even
    /// still existed under that name. Calling it from an unconditional test
    /// makes a Unix build type-check the unix arm, and a Unix run execute it.
    #[test]
    fn a_fresh_pane_has_no_pty() {
        let pane = AhPane::new("test-pane".to_string(), 80, 24);
        assert!(
            !pane.has_pty(),
            "a pane that has never spawned cannot own a PTY master"
        );
    }

    /// On Unix, `has_pty()` reports the descriptor's presence, not a constant.
    ///
    /// The unconditional test above compiles the arm; this one proves it reads
    /// `master_fd` rather than returning a fixed value — a regression that
    /// hard-coded `false` (the shape of the non-unix arm) would pass that test
    /// and silently stop every PTY drain on Unix.
    #[cfg(unix)]
    #[test]
    fn has_pty_follows_the_master_descriptor_on_unix() {
        // `OwnedFd` already arrives through `use super::*`; importing it again
        // here would be a redundant import under `-D warnings`.
        use std::os::fd::{FromRawFd, IntoRawFd};

        let mut pane = AhPane::new("test-pane".to_string(), 80, 24);
        assert!(!pane.has_pty());

        // A real descriptor, so the `Option<OwnedFd>` is exercised as it is in
        // production and closes cleanly when the pane drops.
        let file = std::fs::File::open("/dev/null").expect("open /dev/null");
        // SAFETY: `into_raw_fd` transfers ownership of a valid, open descriptor
        // and nothing else holds it.
        pane.master_fd = Some(unsafe { OwnedFd::from_raw_fd(file.into_raw_fd()) });
        assert!(
            pane.has_pty(),
            "has_pty() must report the presence of master_fd, not a constant"
        );

        pane.master_fd = None;
        assert!(!pane.has_pty());
    }

    /// Verifies pane title can be set and retrieved
    #[test]
    fn test_pane_title() {
        let mut pane = AhPane::new("test-pane".to_string(), 80, 24);

        assert_eq!(pane.title(), "");

        pane.set_title("My Terminal".to_string());
        assert_eq!(pane.title(), "My Terminal");
    }

    #[cfg(unix)]
    #[test]
    fn stale_or_caller_process_identity_is_never_signalled() {
        use std::io::Write as _;
        use std::process::{Command, Stdio};

        let (mut log, log_path) = process_test_log("stale-or-caller-process-identity");
        let caller_pid = unistd::getpid();
        let caller_identity = snapshot_process_tree(caller_pid)
            .into_iter()
            .find(|identity| identity.pid == caller_pid)
            .expect("capture test runner process identity");
        let log_size = test_log_size(&log);
        assert!(
            !signal_process_identity(&caller_identity, Signal::SIGTERM),
            "caller identity was accepted; log={} ({log_size} bytes)",
            log_path.display()
        );

        let mut child = Command::new("sleep")
            .arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn identity fixture");
        let child_pid = Pid::from_raw(child.id() as i32);
        let mut child_identity = snapshot_process_tree(child_pid)
            .into_iter()
            .find(|identity| identity.pid == child_pid)
            .expect("capture child identity");
        child_identity.start_time = child_identity.start_time.saturating_add(1);
        let log_size = test_log_size(&log);
        assert!(
            !signal_process_identity(&child_identity, Signal::SIGKILL),
            "stale child identity was accepted; log={} ({log_size} bytes)",
            log_path.display()
        );
        assert!(
            child.try_wait().expect("query child state").is_none(),
            "stale identity signal killed replacement fixture; log={} ({log_size} bytes)",
            log_path.display()
        );
        child.kill().expect("kill identity fixture through owned handle");
        child.wait().expect("reap identity fixture");
        writeln!(log, "result=caller-and-stale-identities-rejected")
            .expect("write process identity result");
    }

    #[cfg(unix)]
    #[test]
    fn pane_master_is_close_on_exec_and_reply_callback_is_cleared_before_close() {
        use std::io::Write as _;
        use std::os::fd::AsRawFd as _;

        let (mut log, log_path) = process_test_log("master-fd-lifecycle");
        let mut pane = AhPane::new("fd-lifecycle".to_owned(), 80, 24);
        pane.spawn_argv(
            OsStr::new("/bin/sh"),
            &[OsString::from("-c"), OsString::from("sleep 30")],
            None,
            None,
        )
        .unwrap_or_else(|error| {
            panic!(
                "spawn pane fixture: {error}; log={} ({} bytes)",
                log_path.display(),
                test_log_size(&log)
            )
        });
        let master_fd = pane.master_fd().expect("pane owns master fd");
        // SAFETY: the pane owns `master_fd` for this query.
        let descriptor_flags = unsafe { libc::fcntl(master_fd, libc::F_GETFD) };
        writeln!(log, "master_fd={master_fd}\nfd_flags={descriptor_flags:#x}")
            .expect("write master descriptor diagnostics");
        let log_size = test_log_size(&log);
        assert!(
            descriptor_flags >= 0 && descriptor_flags & libc::FD_CLOEXEC != 0,
            "pane master was inheritable across exec; log={} ({log_size} bytes)",
            log_path.display()
        );

        pane.kill().unwrap_or_else(|error| {
            panic!(
                "terminate pane fixture: {error}; log={} ({} bytes)",
                log_path.display(),
                test_log_size(&log)
            )
        });
        let probe_path = log_path.with_extension("probe");
        let probe = std::fs::OpenOptions::new()
            .create_new(true)
            .read(true)
            .write(true)
            .open(&probe_path)
            .expect("create reply callback probe");
        let probe_fd = probe.as_raw_fd();
        // Put the probe at the old descriptor number. A stale callback would
        // write the cursor-position reply into this unrelated file.
        // SAFETY: both descriptors are valid, and the duplicate is closed below
        // when it is distinct from the File-owned descriptor.
        let duplicated = unsafe { libc::dup2(probe_fd, master_fd) };
        assert_eq!(
            duplicated,
            master_fd,
            "failed to reuse former master descriptor; log={} ({} bytes)",
            log_path.display(),
            test_log_size(&log)
        );
        pane.terminal_state_mut().process_data(b"\x1b[6n");
        if master_fd != probe_fd {
            // SAFETY: this closes only the descriptor created by dup2.
            unsafe { libc::close(master_fd) };
        }
        let probe_size = probe.metadata().expect("read callback probe metadata").len();
        writeln!(
            log,
            "probe={}\nprobe_size={probe_size}",
            probe_path.display()
        )
        .expect("write callback diagnostics");
        let log_size = test_log_size(&log);
        assert_eq!(
            probe_size,
            0,
            "terminal reply used a closed and reused PTY descriptor; log={} ({log_size} bytes)",
            log_path.display()
        );
    }

    #[cfg(unix)]
    #[test]
    fn exited_child_output_remains_drainable_until_pty_closes() {
        use std::io::Write as _;

        const MARKER: &str = "AH-PANE-FINAL-OUTPUT";
        let (mut log, log_path) = process_test_log("post-exit-output-drain");
        let mut pane = AhPane::new("post-exit-output".to_owned(), 80, 24);
        pane.spawn_argv(OsStr::new("printf"), &[OsString::from(MARKER)], None, None)
            .unwrap_or_else(|error| {
                panic!(
                    "spawn final output fixture: {error}; log={} ({} bytes)",
                    log_path.display(),
                    test_log_size(&log)
                )
            });

        let exit_deadline = Instant::now() + Duration::from_secs(5);
        while pane.is_running() && Instant::now() < exit_deadline {
            pane.check_child_status();
            std::thread::sleep(Duration::from_millis(1));
        }
        writeln!(log, "state_before_read={:?}", pane.state()).expect("write pre-drain diagnostics");
        let log_size = test_log_size(&log);
        assert!(
            !pane.is_running(),
            "fixture did not exit before PTY drain; log={} ({log_size} bytes)",
            log_path.display()
        );
        assert!(
            !pane.output_drain_complete(),
            "pane closed immediately on child exit; log={} ({log_size} bytes)",
            log_path.display()
        );

        while pane.read_and_process().expect("drain final PTY output") > 0 {}
        let contents = pane.terminal_state().parser().screen().contents();
        writeln!(log, "screen={contents:?}").expect("write final screen diagnostics");
        let log_size = test_log_size(&log);
        assert!(
            contents.contains(MARKER),
            "final child output was lost after exit; log={} ({log_size} bytes)",
            log_path.display()
        );
        assert!(
            pane.output_drain_complete(),
            "pane did not observe PTY closure after draining; log={} ({log_size} bytes)",
            log_path.display()
        );
    }
}
