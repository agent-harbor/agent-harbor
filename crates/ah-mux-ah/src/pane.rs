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
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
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
struct ProcessTreeSnapshot {
    identities: Vec<ProcessIdentity>,
    failures: Vec<String>,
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
    parent_pid: Pid,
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
        parent_pid: Pid::from_raw(
            fields[1]
                .parse()
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?,
        ),
        start_time: fields[19]
            .parse()
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?,
    })
}

#[cfg(target_os = "linux")]
fn linux_task_ids(pid: Pid) -> io::Result<Vec<i32>> {
    let task_path = format!("/proc/{}/task", pid.as_raw());
    let entries = std::fs::read_dir(&task_path).map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("failed to enumerate {task_path}: {error}"),
        )
    })?;
    let mut tids = Vec::new();

    for entry in entries {
        let entry = entry.map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("failed to enumerate an entry in {task_path}: {error}"),
            )
        })?;
        let tid = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<i32>().ok())
            .filter(|tid| *tid > 0)
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "invalid thread entry in {task_path}: {:?}",
                        entry.file_name()
                    ),
                )
            })?;
        tids.push(tid);
    }

    tids.sort_unstable();
    tids.dedup();
    Ok(tids)
}

#[cfg(target_os = "linux")]
#[derive(Default)]
struct LinuxChildrenSnapshot {
    children: Vec<Pid>,
    failures: Vec<String>,
}

#[cfg(target_os = "linux")]
fn linux_process_children_once(pid: Pid) -> LinuxChildrenSnapshot {
    let mut result = LinuxChildrenSnapshot::default();
    let tids_before = match linux_task_ids(pid) {
        Ok(tids) => tids,
        Err(error) => {
            result.failures.push(error.to_string());
            return result;
        }
    };

    for tid in &tids_before {
        let children_path = format!("/proc/{}/task/{tid}/children", pid.as_raw());
        let contents = match std::fs::read_to_string(&children_path) {
            Ok(contents) => contents,
            Err(error) => {
                result.failures.push(format!("failed to read {children_path}: {error}"));
                continue;
            }
        };
        for raw_child in contents.split_ascii_whitespace() {
            match raw_child.parse::<i32>() {
                Ok(child) if child > 1 => result.children.push(Pid::from_raw(child)),
                Ok(child) => {
                    result.failures.push(format!("unsafe child PID in {children_path}: {child}"))
                }
                Err(error) => result.failures.push(format!(
                    "invalid child PID in {children_path}: {raw_child}: {error}"
                )),
            }
        }
    }

    match linux_task_ids(pid) {
        Ok(tids_after) if tids_after != tids_before => result.failures.push(format!(
            "thread set for process {} changed during child enumeration: before={tids_before:?}, after={tids_after:?}",
            pid.as_raw()
        )),
        Ok(_) => {}
        Err(error) => result.failures.push(error.to_string()),
    }
    result.children.sort_unstable_by_key(|child| child.as_raw());
    result.children.dedup();
    result
}

#[cfg(target_os = "linux")]
fn linux_process_children(pid: Pid) -> LinuxChildrenSnapshot {
    // A single read of `children` is explicitly allowed to skip entries while
    // children exit. Requiring two identical, internally stable task scans also
    // catches a TID created or removed while the first scan is in flight. If
    // churn never settles, retain every child we did see and make the caller
    // report that the resulting process-tree snapshot is incomplete.
    // https://docs.kernel.org/filesystems/proc.html#proc-pid-task-tid-children-information-about-task-children
    const MAX_ATTEMPTS: usize = 4;

    let mut discovered = Vec::new();
    let mut failures = Vec::new();
    let mut previous_complete = None;
    for attempt in 1..=MAX_ATTEMPTS {
        let scan = linux_process_children_once(pid);
        discovered.extend(scan.children.iter().copied());
        if scan.failures.is_empty() {
            if previous_complete.as_ref() == Some(&scan.children) {
                return LinuxChildrenSnapshot {
                    children: scan.children,
                    failures: Vec::new(),
                };
            }
            previous_complete = Some(scan.children);
        } else {
            previous_complete = None;
            failures.extend(
                scan.failures.into_iter().map(|failure| format!("attempt {attempt}: {failure}")),
            );
        }
    }

    discovered.sort_unstable_by_key(|child| child.as_raw());
    discovered.dedup();
    failures.sort();
    failures.dedup();
    failures.push(format!(
        "child scan for process {} did not stabilize after {MAX_ATTEMPTS} attempts",
        pid.as_raw()
    ));
    LinuxChildrenSnapshot {
        children: discovered,
        failures,
    }
}

#[cfg(unix)]
fn snapshot_process_tree(root: Pid) -> ProcessTreeSnapshot {
    #[cfg(target_os = "linux")]
    {
        let mut identities = Vec::new();
        let mut failures = Vec::new();
        let mut pending = vec![(root, 0usize, None::<ProcessIdentity>)];
        while let Some((pid, depth, expected_parent)) = pending.pop() {
            if let Some(previous) = identities
                .iter_mut()
                .find(|previous: &&mut ProcessIdentity| previous.pid == pid)
            {
                match linux_process_snapshot(pid) {
                    Ok(snapshot) if snapshot.start_time != previous.start_time => {
                        failures.push(format!("PID {pid} was reused during tree capture"));
                    }
                    Ok(_) => previous.depth = previous.depth.max(depth),
                    Err(error) if error.kind() != io::ErrorKind::NotFound => failures.push(
                        format!("failed to revalidate duplicate process {pid}: {error}"),
                    ),
                    Err(_) => {}
                }
                continue;
            }

            let process = match linux_process_snapshot(pid) {
                Ok(snapshot) => snapshot,
                Err(error) => {
                    failures.push(format!(
                        "failed to capture process {pid} while snapshotting root {root}: {error}"
                    ));
                    continue;
                }
            };
            if let Some(parent) = &expected_parent {
                let parent_is_current = linux_process_snapshot(parent.pid)
                    .is_ok_and(|snapshot| snapshot.start_time == parent.start_time)
                    && match &parent.pidfd {
                        Ok(pidfd) => pidfd.send_signal(0).is_ok(),
                        Err(ah_proc_contain::linux::pidfd::PidFdError::NotSupported) => true,
                        Err(_) => false,
                    };
                if !parent_is_current || process.parent_pid != parent.pid {
                    failures.push(format!(
                        "process {pid} no longer belongs to captured parent {} during tree capture",
                        parent.pid
                    ));
                    continue;
                }
            }

            let identity = process_identity(pid, process.start_time, depth);
            let current = linux_process_snapshot(pid);
            if !current.is_ok_and(|current| {
                current.start_time == process.start_time
                    && expected_parent
                        .as_ref()
                        .is_none_or(|parent| current.parent_pid == parent.pid)
            }) {
                failures.push(format!(
                    "process {pid} changed identity before its task scan"
                ));
                continue;
            }
            let children = linux_process_children(pid);
            failures.extend(children.failures);
            if !linux_process_snapshot(pid)
                .is_ok_and(|current| current.start_time == process.start_time)
            {
                failures.push(format!(
                    "process {pid} changed identity during its task scan"
                ));
                identities.push(identity);
                continue;
            }
            pending.extend(
                children
                    .children
                    .into_iter()
                    .map(|child| (child, depth + 1, Some(identity.clone()))),
            );
            identities.push(identity);
        }
        identities.sort_by_key(|identity| std::cmp::Reverse(identity.depth));
        ProcessTreeSnapshot {
            identities,
            failures,
        }
    }

    #[cfg(not(target_os = "linux"))]
    {
        let system = System::new_all();
        let root_sys = SysPid::from_u32(root.as_raw() as u32);
        let Some(root_process) = system.process(root_sys) else {
            return ProcessTreeSnapshot {
                identities: Vec::new(),
                failures: Vec::new(),
            };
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
        ProcessTreeSnapshot {
            identities,
            failures: Vec::new(),
        }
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

/// What a pane's owner wants done when the pane's process ends on its own: a
/// command to run in the pane in its place, or `None` to let the pane end.
///
/// This is how the native multiplexer reopens a crashed viewer in its own pane
/// (`specs/Live-Upgrades.md` § Restart in place, OD-3): the policy is asked
/// once per exit, with the state the process ended in, and never for a process
/// the owner ended itself ([`AhPane::kill`]).
pub type ExitPolicy = Box<dyn FnMut(PaneState) -> Option<RespawnCommand> + Send + Sync>;

/// A command an [`ExitPolicy`] runs in a pane in place of the one that ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RespawnCommand {
    /// A shell command, as [`AhPane::spawn`] takes it.
    pub command: String,
    pub cwd: Option<std::path::PathBuf>,
    /// Variables added to the pane's environment.
    pub env: Vec<(String, String)>,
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

    /// Parent-side duplicate of the PTY slave, held open purely so the tty is
    /// not torn down the moment the child dies.
    ///
    /// The child's three stdio descriptors are the only other slave references,
    /// so without this duplicate the child's own exit closes the last slave in
    /// the system. On Linux that is benign: bytes already queued on the line
    /// discipline stay readable on the master until the master itself closes.
    /// On Darwin it is not. The BSD tty layer runs its close path on the *last*
    /// slave reference: `ttylclose` first calls `ttywflush`, which waits for the
    /// master to consume the queued output, and if that wait does not succeed it
    /// falls back to `ttyflush(FREAD | FWRITE)` — silently discarding whatever
    /// the child printed on its way out. Measured on macOS 26 (Darwin 25.5): a
    /// parent that does not read gets roughly one second of grace, after which
    /// the child's exit becomes observable and its final output is gone. That is
    /// exactly how a short-lived command (`printf foo`, an editor's farewell
    /// screen restore) loses its last frame in a pane whose owner happened to be
    /// busy for a second.
    ///
    /// Holding one extra slave reference means the child's exit is no longer the
    /// tty's last close, so that timed flush never runs and the queued bytes wait
    /// for us indefinitely instead of for one second. The trade is that the child
    /// then cannot *finish* exiting until the master drains — see
    /// [`Self::pump_pending_output`], which is what guarantees that draining
    /// always happens — and that this descriptor must be given back, which
    /// [`Self::release_retained_slave`] does as soon as draining is provably
    /// finished. Do not "simplify" this field away: on macOS it is the only
    /// thing that bounds output retention by the pane's own drain instead of by
    /// a kernel timer.
    ///
    /// Background on the BSD tty close/flush semantics:
    /// <https://github.com/apple-oss-distributions/xnu/blob/main/bsd/kern/tty.c>
    /// (`ttywflush`, `ttywait`, `ttylclose`) and the pty slave close in
    /// <https://github.com/apple-oss-distributions/xnu/blob/main/bsd/kern/tty_ptmx.c>
    #[cfg(unix)]
    retained_slave_fd: Option<OwnedFd>,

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

    /// Bytes the pane consumed from the master on its own initiative (while
    /// polling child status) and has not yet reported to `read_and_process`.
    ///
    /// Callers treat that method's return value as "this pane produced output,
    /// repaint it", so output must be announced exactly once regardless of
    /// which internal path happened to read it.
    #[cfg(unix)]
    unreported_drained_bytes: usize,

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

    /// What to do when the pane's process ends on its own ([`ExitPolicy`]).
    exit_policy: Option<ExitPolicy>,

    /// Whether the exit of the pane's current (or last) process needs no
    /// policy: it was already handled, or the owner ended it with
    /// [`Self::kill`]. A spawn clears it.
    exit_handled: bool,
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
            retained_slave_fd: None,
            #[cfg(unix)]
            child: None,
            #[cfg(unix)]
            pty_closed: true,
            #[cfg(unix)]
            exit_output_deadline: None,
            #[cfg(unix)]
            unreported_drained_bytes: 0,
            state: PaneState::NotStarted,
            title: String::new(),
            cwd: None,
            cols,
            rows,
            _write_tx: None,
            exit_policy: None,
            exit_handled: true,
        }
    }

    /// Set (or clear) what happens when the pane's process ends on its own.
    pub fn set_exit_policy(&mut self, policy: Option<ExitPolicy>) {
        self.exit_policy = policy;
    }

    /// Ask the [`ExitPolicy`] about a process that ended on its own since the
    /// last call, and run the command it names in the pane ([`Self::respawn`]).
    /// Returns whether the pane was respawned. The policy is asked once per
    /// exit, and never about a process the owner ended with [`Self::kill`].
    pub fn apply_exit_policy(&mut self) -> bool {
        if self.exit_handled || !matches!(self.state, PaneState::Exited(_) | PaneState::Signaled(_))
        {
            return false;
        }
        self.exit_handled = true;
        let state = self.state;
        let Some(respawn) = self.exit_policy.as_mut().and_then(|policy| policy(state)) else {
            return false;
        };
        let env: Vec<(&str, &str)> = respawn
            .env
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        match self.respawn(Some(&respawn.command), respawn.cwd.as_deref(), Some(&env)) {
            Ok(()) => true,
            Err(error) => {
                tracing::warn!(pane_id = %self.id, %error, "could not respawn the pane after its process ended");
                false
            }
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

    /// The pid of the process the pane runs, while it has one: the identity a
    /// caller compares to tell an in-place `execve` (same pid) from a respawn
    /// (a new one).
    /// Non-Unix panes never spawn a process, so this is always `None` there.
    pub fn process_id(&self) -> Option<u32> {
        #[cfg(unix)]
        {
            self.child.as_ref().map(std::process::Child::id)
        }
        #[cfg(not(unix))]
        {
            None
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

/// Result of one non-blocking read from a PTY master.
///
/// The distinction that matters is `Empty` (nothing queued *right now*, the pane
/// stays alive) versus `Closed` (nothing will ever be queued again). Callers
/// must not conflate them: `Empty` is the state in which the parent still owes
/// the child a drain, `Closed` is the state in which the pane can be retired.
#[cfg(unix)]
enum MasterRead {
    /// Bytes were consumed from the master and fed to the terminal parser.
    Data(usize),
    /// The master had nothing queued (`EAGAIN`/`EWOULDBLOCK`).
    Empty,
    /// The master reached end-of-file, spelled `EOF` on BSDs and `EIO` on Linux.
    Closed,
}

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

    /// Replace this pane's process with `command`, in place: the process the
    /// pane runs, and the tree it still has, is ended ([`Self::kill`]); the
    /// screen starts empty, the title is cleared, and `command` runs in the
    /// same pane, at the same size. This is the native multiplexer's respawn
    /// (`specs/Live-Upgrades.md` § Restart in place, OD-3): how a crashed
    /// viewer reopens in its own pane. A crashed process has no tree left to
    /// end: what it forked was reparented when it died. If ending the old
    /// process fails, the pane is left without a process and the error is
    /// returned.
    pub fn respawn(
        &mut self,
        command: Option<&str>,
        cwd: Option<&Path>,
        env: Option<&[(&str, &str)]>,
    ) -> Result<(), PaneError> {
        self.kill()?;
        self.terminal_state = TerminalState::new(self.rows, self.cols);
        self.title.clear();
        self.spawn(command, cwd, env)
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

        // Take the parent's own slave reference *before* the three stdio copies
        // are surrendered to `Command`, which consumes them at spawn and leaves
        // the parent holding no slave at all. See `retained_slave_fd` for why a
        // pane that owns no slave loses the child's final output on Darwin.
        //
        // F_DUPFD_CLOEXEC (rather than a plain dup) matters for the same reason
        // the master is made close-on-exec above: an inherited slave keeps the
        // PTY alive in an unrelated process and prevents the compositor from
        // ever observing completion. The duplicate is a *separate* descriptor
        // from the three handed to `Stdio`, and `Command` installs the child's
        // stdio with dup2 — which clears FD_CLOEXEC on the child's copies — so
        // marking this one close-on-exec cannot deprive the child of its tty.
        // SAFETY: `slave_file` owns a valid descriptor for the whole call.
        let retained_slave_raw =
            unsafe { libc::fcntl(slave_file.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
        if retained_slave_raw < 0 {
            return Err(PaneError::Io(io::Error::last_os_error()));
        }
        // SAFETY: fcntl(F_DUPFD_CLOEXEC) returned a fresh descriptor that no
        // other object owns, so transferring ownership to `OwnedFd` is sound.
        let retained_slave = unsafe { OwnedFd::from_raw_fd(retained_slave_raw) };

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
        // Adopt the retained slave only once the child exists; on a spawn error
        // the local binding drops and the descriptor is closed instead of being
        // leaked into a pane that owns no PTY.
        self.retained_slave_fd = Some(retained_slave);
        self.pty_closed = false;
        self.exit_output_deadline = None;
        self.unreported_drained_bytes = 0;
        self.state = PaneState::Running;
        self.exit_handled = false;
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

    /// Perform one non-blocking read from the master and feed it to the parser.
    ///
    /// This is the single place that touches the master descriptor, so every
    /// caller agrees on how the three interesting outcomes are spelled. It
    /// deliberately performs no state transitions: deciding what "closed" means
    /// for the pane belongs to the callers below, which differ in whether they
    /// may re-enter [`Self::check_child_status`].
    fn read_master_once(&mut self) -> Result<MasterRead, PaneError> {
        let master_fd = self.master_fd.as_ref().ok_or(PaneError::NotRunning)?;

        let mut buf = [0u8; 4096];

        // Use non-blocking read
        let fd = master_fd.as_raw_fd();
        // SAFETY: We're reading from a valid file descriptor into a valid buffer
        let n = unsafe { libc::read(fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };

        if n < 0 {
            let errno = io::Error::last_os_error();
            if errno.kind() == io::ErrorKind::WouldBlock {
                return Ok(MasterRead::Empty);
            }
            // Linux reports EIO after the final PTY slave closes; other Unix
            // systems generally report EOF. Both mean output is fully drained.
            if errno.raw_os_error() == Some(libc::EIO) {
                return Ok(MasterRead::Closed);
            }
            return Err(PaneError::Io(errno));
        }

        if n == 0 {
            return Ok(MasterRead::Closed);
        }

        let bytes_read = n as usize;
        self.terminal_state.process_data(&buf[..bytes_read]);

        Ok(MasterRead::Data(bytes_read))
    }

    /// Read available data from the PTY and process it through the terminal state
    ///
    /// Returns the number of bytes read, or 0 if no data is available.
    pub fn read_and_process(&mut self) -> Result<usize, PaneError> {
        // Hand back anything a status poll had to consume on the pane's behalf
        // (see `pump_pending_output`) before touching the descriptor. Callers
        // use the byte count as a "this pane changed, repaint it" signal, so
        // output must be reported exactly once no matter which path read it.
        let already_drained = std::mem::take(&mut self.unreported_drained_bytes);
        if already_drained > 0 {
            return Ok(already_drained);
        }

        // At most two iterations: the second one only happens after the retained
        // slave has been released, and releasing it is not repeatable.
        loop {
            match self.read_master_once()? {
                MasterRead::Data(bytes_read) => return Ok(bytes_read),
                MasterRead::Empty => {
                    // Nothing is queued right now. If the child has also been
                    // reaped, no further bytes can ever appear — every write it
                    // made reached the line discipline before it exited — so the
                    // pane is provably drained and the retained slave has done
                    // its job. Dropping it now lets the master finally report
                    // EOF/EIO, which is what makes `output_drain_complete()`
                    // true and lets the compositor retire the pane. Keeping it
                    // open past this point would trade lost output for a pane
                    // that never closes and a descriptor that never returns.
                    if !self.is_running() && self.release_retained_slave() {
                        continue;
                    }
                    return Ok(0);
                }
                MasterRead::Closed => {
                    self.close_master_pty();
                    self.check_child_status();
                    return Ok(0);
                }
            }
        }
    }

    /// Consume everything the master has queued right now, without reporting it.
    ///
    /// Draining is a precondition for the child being able to *finish* exiting,
    /// not merely a way to collect output. Darwin holds an exiting process in
    /// its controlling terminal's teardown until the master has consumed the
    /// output still queued on the tty; with [`Self::retained_slave_fd`] held
    /// that wait is no longer bounded by the kernel's one-second flush timer, so
    /// it lasts until this pane reads. Concretely: `printf foo` writes its 20
    /// bytes and parks in "exiting" state (`ps` reports state `E`) until someone
    /// reads them. A caller that only polled `check_child_status` would then
    /// wait forever for an exit that its own silence was preventing — verified
    /// by observing a pane whose child stayed unreaped for the full length of a
    /// five-second poll loop.
    ///
    /// Reading is exactly what releases it, so status polling pumps the master
    /// first and remembers the byte count for the next `read_and_process`.
    /// Draining here is also what makes the output *survivable* for callers that
    /// poll status without reading, which is the shape the pane's own tests use.
    fn pump_pending_output(&mut self) {
        // Status polling must stay cheap for the render loop, so a child that
        // writes faster than we read cannot hold this call hostage: consume a
        // bounded chunk and let the next poll continue. Progress is all the
        // exiting child needs, and `read_and_process` still drains without a cap.
        const MAX_CHUNKS_PER_POLL: usize = 64;

        for _ in 0..MAX_CHUNKS_PER_POLL {
            if self.master_fd.is_none() {
                break;
            }
            match self.read_master_once() {
                Ok(MasterRead::Data(bytes_read)) => self.unreported_drained_bytes += bytes_read,
                // `Closed` is deliberately treated like `Empty` here: retiring
                // the pane is `read_and_process`/`output_drain_complete`'s
                // decision, and taking it inside a status poll would close the
                // pane in the same breath that reports the exit — leaving no
                // interval in which an owner can notice the exit, render a final
                // frame, and only then let the pane go.
                Ok(MasterRead::Empty | MasterRead::Closed) => break,
                Err(error) => {
                    warn!(pane_id = %self.id, %error, "Failed to drain pane PTY while polling child status");
                    break;
                }
            }
        }
    }

    /// Drop the parent-side slave duplicate, if one is still held.
    ///
    /// Returns whether a descriptor was actually released, so callers can tell a
    /// state change (retry the read — the master's EOF is now reachable) from a
    /// no-op (the answer will not change, stop looping).
    fn release_retained_slave(&mut self) -> bool {
        self.retained_slave_fd.take().is_some()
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
    ///
    /// Polling the child also drains whatever the PTY has queued: on Darwin an
    /// exiting session leader cannot complete its exit until the master consumes
    /// its output, so a poll that did not read could never observe the exit.
    /// See [`Self::pump_pending_output`].
    pub fn check_child_status(&mut self) {
        self.pump_pending_output();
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
        // Tearing the pane down ends any interest in its output, so the slave we
        // were holding on the tty's behalf has nothing left to protect. Release
        // it here rather than only on the drained-read path so that panes killed
        // mid-flight, dropped, or retired by the post-exit grace deadline cannot
        // leak a descriptor — `close_master_pty` is on every teardown route
        // (`kill`, `output_drain_complete`, and the EOF/EIO read paths).
        self.release_retained_slave();
        self.pty_closed = true;
    }

    /// Kill the child process
    pub fn kill(&mut self) -> Result<(), PaneError> {
        // The owner ends this process: no exit policy runs for it.
        self.exit_handled = true;
        let Some(root_pid) = self.child_pid() else {
            return Ok(());
        };

        // Capture descendants while the root still owns them. Once the editor
        // exits, daemonized helpers are reparented and can no longer be found by
        // walking the root's process tree.
        let snapshot = snapshot_process_tree(root_pid);
        let identities = snapshot.identities;
        self.close_master_pty();
        send_tree_signal(&identities, Signal::SIGTERM);

        let graceful_deadline = Instant::now() + Duration::from_secs(1);
        let mut survivors;
        loop {
            self.check_child_status();
            survivors = surviving_processes(&identities);
            if (survivors.is_empty() && self.child.is_none()) || Instant::now() >= graceful_deadline
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        if !survivors.is_empty() || self.child.is_some() {
            send_tree_signal(&survivors, Signal::SIGKILL);
            // The owned handle cannot suffer PID reuse while it remains
            // unreaped. It is therefore the safe final fallback when the root
            // could not be captured through procfs or pidfd_open.
            if let Some(child) = self.child.as_mut() {
                let _ = child.kill();
            }
            let force_deadline = Instant::now() + Duration::from_secs(1);
            loop {
                self.check_child_status();
                survivors = surviving_processes(&survivors);
                if (survivors.is_empty() && self.child.is_none())
                    || Instant::now() >= force_deadline
                {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }

        // A SIGKILLed direct child still needs waitpid. Polling above gives the
        // kernel a bounded window to publish the exit; this final call performs
        // the reap and updates pane state.
        self.check_child_status();
        if survivors.is_empty() && self.child.is_none() && snapshot.failures.is_empty() {
            return Ok(());
        }

        let mut remaining =
            survivors.iter().map(|identity| identity.pid.as_raw()).collect::<Vec<_>>();
        if self.child.is_some() && !remaining.contains(&root_pid.as_raw()) {
            remaining.push(root_pid.as_raw());
        }
        let mut failure = format!(
            "root pid {} left pids {remaining:?} after TERM/KILL escalation",
            root_pid.as_raw()
        );
        if !snapshot.failures.is_empty() {
            failure.push_str("; incomplete process-tree snapshot: ");
            failure.push_str(&snapshot.failures.join("; "));
        }
        Err(PaneError::ProcessTermination(failure))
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

    /// Respawn is not supported on this platform: it fails as [`Self::spawn`]
    /// does.
    pub fn respawn(
        &mut self,
        command: Option<&str>,
        cwd: Option<&Path>,
        env: Option<&[(&str, &str)]>,
    ) -> Result<(), PaneError> {
        self.spawn(command, cwd, env)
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

    /// `respawn` replaces the pane's process in place (`specs/Live-Upgrades.md`
    /// § Restart in place, OD-3): the old process is gone, the new one runs
    /// the given command in the same pane, and the screen starts empty rather
    /// than showing what the old process drew.
    #[cfg(unix)]
    #[test]
    fn respawn_replaces_the_process_in_place() {
        use std::io::Write as _;

        let (mut log, log_path) = process_test_log("respawn_replaces_the_process_in_place");
        let read_screen = |pane: &mut AhPane, marker: &str| {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let _ = pane.read_and_process();
                let contents = pane.terminal_state().parser().screen().contents();
                if contents.contains(marker) || Instant::now() >= deadline {
                    return contents;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        let mut pane = AhPane::new("respawn-pane".to_string(), 80, 24);
        pane.spawn(Some("echo old-viewer; exec sleep 300"), None, None)
            .expect("spawn the first process");
        let first = read_screen(&mut pane, "old-viewer");
        let old_pid = pane.child_pid().expect("the first process runs");
        writeln!(log, "first={first:?} pid={old_pid}").expect("write log");

        pane.respawn(Some("echo new-viewer; exec sleep 300"), None, None)
            .expect("respawn");
        let second = read_screen(&mut pane, "new-viewer");
        let new_pid = pane.child_pid().expect("the new process runs");
        writeln!(
            log,
            "second={second:?} pid={new_pid} state={:?}",
            pane.state()
        )
        .expect("write log");
        let old_gone = nix::sys::signal::kill(old_pid, None).is_err();
        let _ = pane.kill();

        let hint = format!("log={} ({} bytes)", log_path.display(), test_log_size(&log));
        assert!(first.contains("old-viewer"), "{hint}");
        assert_ne!(old_pid, new_pid, "{hint}");
        assert!(old_gone, "the old process is ended: {hint}");
        assert!(second.contains("new-viewer"), "{hint}");
        assert!(
            !second.contains("old-viewer"),
            "the screen starts empty: {hint}"
        );
    }

    /// A process that ends on its own is replaced by what the exit policy
    /// names, once per exit, with the state it ended in; a process the owner
    /// ends with `kill` is not, and neither is one whose policy declines.
    #[cfg(unix)]
    #[test]
    fn exit_policy_respawns_a_process_that_ended_on_its_own() {
        use std::io::Write as _;
        use std::sync::Mutex;

        let (mut log, log_path) = process_test_log("exit_policy_respawns");
        let wait_until = |pane: &mut AhPane, done: &dyn Fn(&AhPane) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let _ = pane.read_and_process();
                pane.check_child_status();
                pane.apply_exit_policy();
                if done(pane) || Instant::now() >= deadline {
                    return;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        let seen = Arc::new(Mutex::new(Vec::new()));
        let policy_seen = seen.clone();
        let mut pane = AhPane::new("exit-policy".to_string(), 80, 24);
        pane.set_exit_policy(Some(Box::new(move |state| {
            let mut seen = policy_seen.lock().unwrap();
            seen.push(state);
            (seen.len() == 1).then(|| RespawnCommand {
                command: "echo respawned; exec sleep 300".to_string(),
                cwd: None,
                env: vec![("LU_M4_RESPAWN".to_string(), "1".to_string())],
            })
        })));
        pane.spawn(Some("exit 7"), None, None).expect("spawn");
        wait_until(&mut pane, &|pane| {
            pane.terminal_state().parser().screen().contents().contains("respawned")
        });
        let respawned_pid = pane.process_id();
        writeln!(log, "seen={:?} pid={respawned_pid:?}", seen.lock().unwrap()).unwrap();
        // The owner ends the respawned process: the policy is not asked.
        let _ = pane.kill();
        wait_until(&mut pane, &|_| false);
        let hint = format!("log={} ({} bytes)", log_path.display(), test_log_size(&log));
        assert_eq!(*seen.lock().unwrap(), vec![PaneState::Exited(7)], "{hint}");
        assert!(respawned_pid.is_some(), "{hint}");
        assert!(!pane.is_running(), "{hint}");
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

    #[cfg(target_os = "linux")]
    fn process_test_failure(path: &Path, message: impl std::fmt::Display) -> ! {
        let size = std::fs::metadata(path).map(|metadata| metadata.len()).unwrap_or(0);
        panic!("{message}; log={} ({size} bytes)", path.display());
    }

    #[cfg(target_os = "linux")]
    fn process_test_result<T, E: std::fmt::Display>(
        result: Result<T, E>,
        path: &Path,
        context: &str,
    ) -> T {
        result.unwrap_or_else(|error| process_test_failure(path, format!("{context}: {error}")))
    }

    #[cfg(target_os = "linux")]
    const PROCESS_TREE_FIXTURE: &str =
        "pane::tests::linux_snapshot_and_termination_include_a_non_leader_threads_child";

    /// Linux exposes children under the task that called fork, not necessarily
    /// under the thread-group leader. The test re-executes its own test binary
    /// so the scanned root cannot acquire unrelated children from parallel
    /// libtest cases, then keeps the spawning thread alive in `wait` throughout
    /// the snapshot.
    #[cfg(target_os = "linux")]
    #[test]
    fn linux_snapshot_and_termination_include_a_non_leader_threads_child() {
        use std::io::Write as _;
        use std::process::{Child, Command, ExitStatus, Stdio};

        if let Some(ready_path) = std::env::var_os(PROCESS_TREE_FIXTURE) {
            let worker = std::thread::Builder::new()
                .name("pane-tree-fixture".to_owned())
                .spawn(move || {
                    let worker_tid = unistd::gettid();
                    let mut child = Command::new("sleep")
                        .arg("300")
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .spawn()?;
                    if let Err(error) = std::fs::write(
                        ready_path,
                        format!("{} {}\n", worker_tid.as_raw(), child.id()),
                    ) {
                        let _ = child.kill();
                        let _ = child.wait();
                        return Err(error);
                    }
                    child.wait()
                })
                .expect("spawn fixture worker thread");
            let status = worker
                .join()
                .expect("fixture worker did not panic")
                .expect("fixture worker reaped its child");
            writeln!(std::io::stdout().lock(), "fixture_child_status={status}")
                .expect("record fixture child status");
            assert_eq!(
                status.signal(),
                Some(libc::SIGKILL),
                "fixture descendant was not force-killed"
            );
            return;
        }

        struct FixtureGuard {
            root: Option<Child>,
            descendant: Option<ProcessIdentity>,
            log_path: std::path::PathBuf,
        }

        impl FixtureGuard {
            fn root_pid(&self) -> Option<Pid> {
                self.root.as_ref().map(|child| Pid::from_raw(child.id() as i32))
            }

            fn wait_for_exit(&mut self, timeout: Duration) -> io::Result<Option<ExitStatus>> {
                let deadline = Instant::now() + timeout;
                loop {
                    let Some(root) = self.root.as_mut() else {
                        return Ok(None);
                    };
                    if let Some(status) = root.try_wait()? {
                        self.root = None;
                        return Ok(Some(status));
                    }
                    if Instant::now() >= deadline {
                        return Ok(None);
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
            }

            fn cleanup(&mut self) {
                if let Some(identity) = &self.descendant {
                    let _ = signal_process_identity(identity, Signal::SIGKILL);
                }
                let mut status = self.wait_for_exit(Duration::from_secs(2)).ok().flatten();
                if status.is_none() {
                    if let Some(root_pid) = self.root_pid() {
                        let snapshot = snapshot_process_tree(root_pid);
                        send_tree_signal(&snapshot.identities, Signal::SIGKILL);
                    }
                    if let Some(root) = self.root.as_mut() {
                        let _ = root.kill();
                    }
                    status = self.wait_for_exit(Duration::from_secs(2)).ok().flatten();
                }
                if let Ok(mut log) = std::fs::OpenOptions::new().append(true).open(&self.log_path) {
                    let _ = writeln!(log, "fixture_guard_root_status={status:?}");
                }
            }
        }

        impl Drop for FixtureGuard {
            fn drop(&mut self) {
                self.cleanup();
            }
        }

        let (mut log, log_path) = process_test_log("threaded-child-process-tree");
        let ready_path = log_path.with_extension("ready");
        let executable = process_test_result(
            std::env::current_exe(),
            &log_path,
            "resolve test executable",
        );
        let stdout = process_test_result(log.try_clone(), &log_path, "clone fixture stdout log");
        let stderr = process_test_result(log.try_clone(), &log_path, "clone fixture stderr log");
        let root = process_test_result(
            Command::new(executable)
                .arg("--exact")
                .arg(PROCESS_TREE_FIXTURE)
                .arg("--test-threads=1")
                .arg("--nocapture")
                .env(PROCESS_TREE_FIXTURE, &ready_path)
                .stdin(Stdio::null())
                .stdout(Stdio::from(stdout))
                .stderr(Stdio::from(stderr))
                .spawn(),
            &log_path,
            "spawn isolated threaded-child fixture",
        );
        let mut fixture = FixtureGuard {
            root: Some(root),
            descendant: None,
            log_path: log_path.clone(),
        };
        let expected_root_pid = fixture
            .root_pid()
            .unwrap_or_else(|| process_test_failure(&log_path, "lost fixture root handle"));
        let ready_deadline = Instant::now() + Duration::from_secs(5);
        let ready = loop {
            match std::fs::read_to_string(&ready_path) {
                Ok(ready) if ready.ends_with('\n') => break ready,
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => {
                    process_test_failure(&log_path, format!("read fixture identities: {error}"))
                }
            }
            if Instant::now() >= ready_deadline {
                process_test_failure(&log_path, "fixture did not publish identities within 5s");
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        let fields = ready
            .split_ascii_whitespace()
            .map(str::parse::<i32>)
            .collect::<Result<Vec<_>, _>>();
        let fields = process_test_result(fields, &log_path, "parse fixture identities");
        if fields.len() != 2 {
            process_test_failure(
                &log_path,
                format!("expected worker and child identities, got {fields:?}"),
            );
        }
        let root_pid = expected_root_pid;
        let worker_tid = Pid::from_raw(fields[0]);
        let child_pid = Pid::from_raw(fields[1]);
        let child = process_test_result(
            linux_process_snapshot(child_pid),
            &log_path,
            "capture fixture child identity",
        );
        if child.parent_pid != root_pid {
            process_test_failure(
                &log_path,
                format!(
                    "fixture child {child_pid} has foreign parent {}",
                    child.parent_pid
                ),
            );
        }
        fixture.descendant = Some(process_identity(child_pid, child.start_time, 1));

        let leader_path = format!("/proc/{root_pid}/task/{root_pid}/children");
        let worker_path = format!("/proc/{root_pid}/task/{worker_tid}/children");
        let leader_children = process_test_result(
            std::fs::read_to_string(&leader_path),
            &log_path,
            "read leader children",
        );
        let worker_children = process_test_result(
            std::fs::read_to_string(&worker_path),
            &log_path,
            "read worker children",
        );
        let contains_child = |contents: &str| {
            contents
                .split_ascii_whitespace()
                .filter_map(|field| field.parse::<i32>().ok())
                .any(|pid| pid == child_pid.as_raw())
        };
        let snapshot = snapshot_process_tree(root_pid);
        let captured = snapshot
            .identities
            .iter()
            .map(|identity| (identity.pid.as_raw(), identity.depth))
            .collect::<Vec<_>>();
        process_test_result(
            writeln!(
                log,
                "root_pid={root_pid}\nworker_tid={worker_tid}\nchild_pid={child_pid}\nleader_children={leader_children:?}\nworker_children={worker_children:?}\ncaptured={captured:?}\nsnapshot_failures={:?}",
                snapshot.failures
            ),
            &log_path,
            "record snapshot diagnostics",
        );
        let hint = format!("log={} ({} bytes)", log_path.display(), test_log_size(&log));
        assert_ne!(worker_tid, root_pid, "fixture ran on the leader; {hint}");
        assert!(
            !contains_child(&leader_children) && contains_child(&worker_children),
            "fixture child was not owned exclusively by the worker TID; {hint}"
        );
        assert!(
            snapshot.failures.is_empty(),
            "process-tree snapshot was incomplete: {:?}; {hint}",
            snapshot.failures
        );
        let child_identity = snapshot.identities.iter().find(|identity| identity.pid == child_pid);
        assert_eq!(
            captured,
            [(child_pid.as_raw(), 1), (root_pid.as_raw(), 0)],
            "isolated snapshot did not contain exactly root and worker-thread child; {hint}"
        );
        assert!(
            child_identity
                .is_some_and(|identity| { signal_process_identity(identity, Signal::SIGKILL) }),
            "failed to terminate the captured worker-thread child; {hint}"
        );

        let root_status = process_test_result(
            fixture.wait_for_exit(Duration::from_secs(5)),
            &log_path,
            "wait for fixture root to reap descendant",
        )
        .unwrap_or_else(|| process_test_failure(&log_path, "fixture root did not exit within 5s"));
        let descendant_alive = process_identity_is_current(
            fixture
                .descendant
                .as_ref()
                .unwrap_or_else(|| process_test_failure(&log_path, "lost child identity")),
        );
        process_test_result(
            writeln!(
                log,
                "root_status={root_status}\ndescendant_alive_after_signal={descendant_alive}"
            ),
            &log_path,
            "record termination diagnostics",
        );
        let hint = format!("log={} ({} bytes)", log_path.display(), test_log_size(&log));
        assert!(
            root_status.success() && !descendant_alive,
            "fixture did not verify force-kill and reap its child; {hint}"
        );
        fixture.descendant = None;
    }
    #[cfg(unix)]
    #[test]
    fn stale_or_caller_process_identity_is_never_signalled() {
        use std::io::Write as _;
        use std::process::{Command, Stdio};

        let (mut log, log_path) = process_test_log("stale-or-caller-process-identity");
        let caller_pid = unistd::getpid();
        let caller_identity = snapshot_process_tree(caller_pid)
            .identities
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
            .identities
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

    /// Guards [`AhPane::retained_slave_fd`] specifically, by outlasting the
    /// kernel timer that the retained slave exists to defeat.
    ///
    /// The sibling test above drains promptly, so it is satisfied by the status
    /// poll's pump alone and would stay green if the retained slave were deleted.
    /// This one never touches the pane while the child exits and dies: it sleeps
    /// straight through the BSD tty last-close grace (`ttylclose` → `ttywflush`
    /// waits for the master to consume the queued output, roughly one second on
    /// Darwin 25.5, then `ttyflush`es it away) and only afterwards reads. With no
    /// parent-side slave the child's exit *is* the tty's last close, the timer
    /// runs to completion, and the marker is gone by the time anyone asks for it;
    /// with the retained slave held, the last close has not happened, no timer is
    /// armed, and the bytes are still queued.
    ///
    /// Deliberately no `check_child_status` before the drain: the pump would
    /// consume the output inside the grace window and hide the very thing under
    /// test.
    #[cfg(unix)]
    #[test]
    fn final_output_survives_an_owner_that_stalls_past_the_tty_flush_timer() {
        use std::io::Write as _;

        const MARKER: &str = "AH-PANE-STALLED-OWNER-OUTPUT";
        /// Comfortably past the ~1s Darwin grace, and the whole cost of the
        /// test: the wait is inherent to reproducing a kernel timer expiring.
        const OWNER_STALL: Duration = Duration::from_millis(2000);

        let (mut log, log_path) = process_test_log("stalled-owner-output-drain");
        let mut pane = AhPane::new("stalled-owner-output".to_owned(), 80, 24);
        pane.spawn_argv(OsStr::new("printf"), &[OsString::from(MARKER)], None, None)
            .unwrap_or_else(|error| {
                panic!(
                    "spawn stalled-owner fixture: {error}; log={} ({} bytes)",
                    log_path.display(),
                    test_log_size(&log)
                )
            });

        // The pane is deliberately untouched here — no read, no status poll —
        // which is exactly the state a compositor is in while it is busy
        // elsewhere for a frame or two.
        std::thread::sleep(OWNER_STALL);
        writeln!(log, "stalled_for_ms={}", OWNER_STALL.as_millis())
            .expect("write stall diagnostics");

        // Bounded so a pane that never yields EOF fails the assertion below
        // instead of hanging the suite.
        let drain_deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < drain_deadline {
            match pane.read_and_process() {
                Ok(0) => break,
                Ok(_) => {}
                Err(error) => panic!(
                    "drain stalled-owner PTY output: {error}; log={} ({} bytes)",
                    log_path.display(),
                    test_log_size(&log)
                ),
            }
        }

        let contents = pane.terminal_state().parser().screen().contents();
        writeln!(log, "screen={contents:?}\nstate={:?}", pane.state())
            .expect("write stalled-owner screen diagnostics");
        let log_size = test_log_size(&log);
        assert!(
            contents.contains(MARKER),
            "the tty flush timer discarded the child's final output while the \
             pane's owner was busy — the parent-side slave reference is gone; \
             log={} ({log_size} bytes)",
            log_path.display()
        );

        // Reap the fixture through the pane's own teardown so the test leaves no
        // process behind, and prove that teardown works from this state too.
        pane.kill().unwrap_or_else(|error| {
            panic!(
                "tear down stalled-owner fixture: {error}; log={} ({} bytes)",
                log_path.display(),
                test_log_size(&log)
            )
        });
        assert!(
            pane.retained_slave_fd.is_none(),
            "pane teardown left the retained slave descriptor open; log={} ({} bytes)",
            log_path.display(),
            test_log_size(&log)
        );
    }

    /// A pane dropped without ever being drained must not strand its child.
    ///
    /// [`AhPane::retained_slave_fd`] deliberately stops an exiting child from
    /// *completing* until the master consumes its output, so "wrote, exited, and
    /// still occupies a process slot" is a state a pane can now be dropped in.
    /// Releasing it is `Drop` → [`AhPane::kill`] → [`AhPane::close_master_pty`]:
    /// dropping the master and the retained slave unblocks the exit, and the poll
    /// loop in `kill` performs the `waitpid`. If that chain ever breaks, every
    /// short-lived pane whose owner never read would leave a process behind, so
    /// this asserts the pid is *gone* — `ESRCH`, not merely a zombie.
    #[cfg(unix)]
    #[test]
    fn dropping_an_undrained_pane_does_not_strand_the_exiting_child() {
        use std::io::Write as _;

        let (mut log, log_path) = process_test_log("undrained-pane-drop");
        let mut pane = AhPane::new("undrained-drop".to_owned(), 80, 24);
        pane.spawn_argv(
            OsStr::new("printf"),
            &[OsString::from("AH-PANE-NEVER-READ")],
            None,
            None,
        )
        .unwrap_or_else(|error| {
            panic!(
                "spawn undrained fixture: {error}; log={} ({} bytes)",
                log_path.display(),
                test_log_size(&log)
            )
        });
        let child_pid = pane.child_pid().expect("spawned pane owns a child pid");

        // The retained slave is parent-only. A copy inherited across some later
        // `exec` would hold the PTY open in an unrelated process, so the pane
        // could never observe EOF and `output_drain_complete` would never fire —
        // the same reason the master is made close-on-exec.
        let retained_raw = pane
            .retained_slave_fd
            .as_ref()
            .expect("a spawned pane retains a parent-side slave reference")
            .as_raw_fd();
        // SAFETY: the pane owns `retained_raw` for the duration of this query.
        let retained_flags = unsafe { libc::fcntl(retained_raw, libc::F_GETFD) };
        writeln!(
            log,
            "retained_slave_fd={retained_raw}\nfd_flags={retained_flags:#x}"
        )
        .expect("write retained slave diagnostics");
        assert!(
            retained_flags >= 0 && retained_flags & libc::FD_CLOEXEC != 0,
            "the retained PTY slave was inheritable across exec; log={} ({} bytes)",
            log_path.display(),
            test_log_size(&log)
        );

        // Long enough for the fixture to write and reach the tty's exit path,
        // and deliberately without a single read or status poll — that is the
        // state the retained slave creates and this test exists to escape.
        std::thread::sleep(Duration::from_millis(250));
        drop(pane);

        // `kill` reaps synchronously, so the entry should already be gone; the
        // bounded poll only keeps a slow machine from turning this into a flake.
        let gone_deadline = Instant::now() + Duration::from_secs(5);
        let mut kill_probe = signal::kill(child_pid, None);
        while kill_probe.is_ok() && Instant::now() < gone_deadline {
            std::thread::sleep(Duration::from_millis(10));
            kill_probe = signal::kill(child_pid, None);
        }
        writeln!(log, "pid={child_pid}\nkill0={kill_probe:?}")
            .expect("write undrained drop diagnostics");
        let log_size = test_log_size(&log);
        assert_eq!(
            kill_probe,
            Err(nix::errno::Errno::ESRCH),
            "dropping an undrained pane left pid {child_pid} occupying a process \
             slot; log={} ({log_size} bytes)",
            log_path.display()
        );
    }
}
