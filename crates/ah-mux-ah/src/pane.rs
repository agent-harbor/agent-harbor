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

#[cfg(unix)]
use std::collections::HashMap;
#[cfg(unix)]
use std::ffi::CString;
use std::io;
#[cfg(unix)]
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::path::Path;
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
use nix::unistd::{self, ForkResult, Pid};
#[cfg(unix)]
use sysinfo::{Pid as SysPid, ProcessStatus, System};
use tokio::sync::mpsc;
use tracing::instrument;
#[cfg(unix)]
use tracing::{debug, info, warn};

use crate::layout::PaneId;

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

#[cfg(unix)]
fn snapshot_process_tree(root: Pid) -> Vec<ProcessIdentity> {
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

#[cfg(unix)]
fn surviving_processes(identities: &[ProcessIdentity]) -> Vec<ProcessIdentity> {
    let system = System::new_all();
    identities
        .iter()
        .filter(|identity| process_identity_is_current(&system, identity))
        .cloned()
        .collect()
}

#[cfg(unix)]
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
                let system = System::new_all();
                return process_identity_is_current(&system, identity)
                    && pidfd.send_signal(signal_kind as i32).is_ok();
            }
            Err(PidFdError::NotSupported) => {}
            Err(_) => return false,
        }
    }

    // Other Unix kernels do not offer a portable pidfd equivalent. Refresh
    // identity immediately before the positive-PID signal so a stale snapshot
    // is never knowingly applied to a replacement process.
    let system = System::new_all();
    process_identity_is_current(&system, identity)
        && signal::kill(identity.pid, signal_kind).is_ok()
}

#[cfg(unix)]
fn send_tree_signal(
    root: Pid,
    identities: &[ProcessIdentity],
    signal_kind: Signal,
    signal_root: bool,
) {
    // The pane child creates a new session and is normally its process-group
    // leader. Validate that ownership before using a negative PID: if session
    // setup failed, the child can still share the caller's process group and a
    // blind group signal would terminate Agent Harbor itself. The identity walk
    // below remains the fallback and also reaches descendants that daemonized.
    if signal_root {
        let _ = ah_recorder::signal_pty_process(root.as_raw() as u32, signal_kind as libc::c_int);
    }
    for identity in identities {
        if identity.pid != root {
            let _ = signal_process_identity(identity, signal_kind);
        }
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

    /// Child process ID
    #[cfg(unix)]
    child_pid: Option<Pid>,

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
            child_pid: None,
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
        info!("Spawning process in pane");

        // Create the PTY pair
        let winsize = Winsize {
            ws_row: self.rows,
            ws_col: self.cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };

        let pty_result =
            openpty(Some(&winsize), None).map_err(|e| PaneError::PtyCreation(e.to_string()))?;

        let master_fd = pty_result.master;
        let slave_fd = pty_result.slave;

        // Fork to create child process
        // SAFETY: We're calling fork which is safe in a single-threaded context.
        // After fork, the child immediately execs, which is the safe pattern.
        match unsafe { unistd::fork() } {
            Ok(ForkResult::Child) => {
                // Child process
                drop(master_fd); // Close master in child

                // Create a new session and set controlling terminal
                unistd::setsid().ok();

                // Set the slave as the controlling terminal
                // SAFETY: TIOCSCTTY is a valid ioctl for setting controlling terminal
                unsafe {
                    libc::ioctl(slave_fd.as_raw_fd(), libc::TIOCSCTTY as _, 0);
                }

                // Duplicate slave to stdin, stdout, stderr
                // SAFETY: dup2 is a standard POSIX function that duplicates file descriptors
                unsafe {
                    libc::dup2(slave_fd.as_raw_fd(), libc::STDIN_FILENO);
                    libc::dup2(slave_fd.as_raw_fd(), libc::STDOUT_FILENO);
                    libc::dup2(slave_fd.as_raw_fd(), libc::STDERR_FILENO);
                }

                // Close the original slave fd if it's not one of 0, 1, 2
                if slave_fd.as_raw_fd() > 2 {
                    drop(slave_fd);
                }

                // Change working directory if specified
                if let Some(dir) = cwd {
                    std::env::set_current_dir(dir).ok();
                }

                // Set additional environment variables
                if let Some(vars) = env {
                    for (key, value) in vars {
                        std::env::set_var(key, value);
                    }
                }

                // Set TERM environment variable
                std::env::set_var("TERM", "xterm-256color");

                // Determine the command to run
                let shell = command
                    .map(|s| s.to_string())
                    .or_else(|| std::env::var("SHELL").ok())
                    .unwrap_or_else(|| "/bin/sh".to_string());

                // Execute the command
                let c_shell = CString::new(shell.as_str()).unwrap();
                let c_args: Vec<CString> = vec![c_shell.clone()];
                let c_args_refs: Vec<&std::ffi::CStr> =
                    c_args.iter().map(|s| s.as_c_str()).collect();

                // If there's a custom command, run it via shell -c
                if let Some(cmd) = command {
                    let c_flag = CString::new("-c").unwrap();
                    let c_cmd = CString::new(cmd).unwrap();
                    let shell_cstr = CString::new(
                        std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".to_string()),
                    )
                    .unwrap();
                    let args: Vec<&std::ffi::CStr> =
                        vec![shell_cstr.as_c_str(), c_flag.as_c_str(), c_cmd.as_c_str()];
                    unistd::execvp(&shell_cstr, &args).ok();
                } else {
                    unistd::execvp(&c_shell, &c_args_refs).ok();
                }

                // If exec fails, exit
                std::process::exit(127);
            }
            Ok(ForkResult::Parent { child }) => {
                // Parent process
                drop(slave_fd); // Close slave in parent

                self.child_pid = Some(child);
                self.master_fd = Some(master_fd);
                self.state = PaneState::Running;
                self.cwd = cwd.map(|p| p.to_string_lossy().to_string());

                // Set up the write reply callback for terminal queries
                let master_raw_fd = self.master_fd.as_ref().unwrap().as_raw_fd();

                // Put the master PTY in non-blocking mode so `read_and_process`
                // honors its documented non-blocking contract (returns
                // `WouldBlock` → `Ok(0)` instead of blocking the caller's
                // render/pump loop while the child is alive with no pending
                // output). Without this the `WouldBlock` branch is unreachable and
                // a live pump would stall on the first empty read.
                // SAFETY: `master_raw_fd` is a valid open fd owned by this pane.
                unsafe {
                    let flags = libc::fcntl(master_raw_fd, libc::F_GETFL);
                    if flags >= 0 {
                        libc::fcntl(master_raw_fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
                    }
                }
                self.terminal_state.set_write_reply(Arc::new(move |data| {
                    // SAFETY: We're writing to a valid file descriptor
                    unsafe {
                        libc::write(
                            master_raw_fd,
                            data.as_ptr() as *const libc::c_void,
                            data.len(),
                        );
                    }
                }));

                debug!(pid = %child, "Child process spawned");
                Ok(())
            }
            Err(e) => Err(PaneError::Fork(e.to_string())),
        }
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
            return Err(PaneError::Io(errno));
        }

        if n == 0 {
            // EOF - child process has exited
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
        if let (Some(master_fd), Some(pid)) = (&self.master_fd, self.child_pid) {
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
        if let Some(pid) = self.child_pid {
            use nix::sys::wait::{WaitPidFlag, WaitStatus, waitpid};

            match waitpid(pid, Some(WaitPidFlag::WNOHANG)) {
                Ok(WaitStatus::Exited(_, code)) => {
                    info!(pid = %pid, code, "Child process exited");
                    self.state = PaneState::Exited(code);
                    self.child_pid = None;
                }
                Ok(WaitStatus::Signaled(_, signal, _)) => {
                    info!(pid = %pid, signal = %signal, "Child process killed by signal");
                    self.state = PaneState::Signaled(signal as i32);
                    self.child_pid = None;
                }
                Ok(WaitStatus::StillAlive) => {
                    // Child is still running
                }
                Ok(status) => {
                    debug!(pid = %pid, ?status, "Child process status changed");
                }
                Err(e) => {
                    // ECHILD means no child process exists
                    if e == nix::Error::ECHILD {
                        self.state = PaneState::Exited(0);
                        self.child_pid = None;
                    }
                }
            }
        }
    }

    /// Kill the child process
    pub fn kill(&mut self) -> Result<(), PaneError> {
        let Some(root_pid) = self.child_pid else {
            return Ok(());
        };

        // Capture descendants while the root still owns them. Once the editor
        // exits, daemonized helpers are reparented and can no longer be found by
        // walking the root's process tree.
        let identities = snapshot_process_tree(root_pid);
        self.master_fd = None;
        send_tree_signal(root_pid, &identities, Signal::SIGTERM, true);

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
            send_tree_signal(
                root_pid,
                &survivors,
                Signal::SIGKILL,
                self.child_pid.is_some(),
            );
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
        if survivors.is_empty() && self.child_pid.is_none() {
            return Ok(());
        }

        let mut remaining =
            survivors.iter().map(|identity| identity.pid.as_raw()).collect::<Vec<_>>();
        if self.child_pid.is_some() && !remaining.contains(&root_pid.as_raw()) {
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
        if self.child_pid.is_some() {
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
        use std::time::{SystemTime, UNIX_EPOCH};

        let path = std::env::temp_dir().join(format!(
            "ah-mux-ah-{name}-{}-{}.log",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("clock after epoch")
                .as_nanos()
        ));
        let mut log = std::fs::File::create(&path).expect("create process identity test log");
        writeln!(log, "test={name}").expect("initialize process identity test log");
        (log, path)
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
        let system = System::new_all();
        let caller_pid = unistd::getpid();
        let caller = system
            .process(SysPid::from_u32(caller_pid.as_raw() as u32))
            .expect("test runner process is visible");
        let caller_identity = process_identity(caller_pid, caller.start_time(), 0);
        assert!(
            !signal_process_identity(&caller_identity, Signal::SIGTERM),
            "caller identity was accepted; log={}",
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
        assert!(
            !signal_process_identity(&child_identity, Signal::SIGKILL),
            "stale child identity was accepted; log={}",
            log_path.display()
        );
        assert!(
            child.try_wait().expect("query child state").is_none(),
            "stale identity signal killed replacement fixture; log={}",
            log_path.display()
        );
        child.kill().expect("kill identity fixture through owned handle");
        child.wait().expect("reap identity fixture");
        writeln!(log, "result=caller-and-stale-identities-rejected")
            .expect("write process identity result");
    }
}
