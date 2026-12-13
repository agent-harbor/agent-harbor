// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// PTY management for spawning and capturing agent sessions
//
// Uses portable-pty for cross-platform PTY support and vt100 for terminal state tracking

use crate::annotation_stage::SharedAnnotationStage;
use crate::event_fusion::{EventFusionBuffer, FusionConfig, FusionOutput, SnapshotTriggerSource};
use crate::format::{RecAgentEvent, RecData, RecResize, RecSnapshot, Record};
use crate::queued_writer::{QueuedWriter, QueuedWriterStatus, WritableWait};
use crate::writer::{AhrWriter, now_ns};
use ah_domain_types::redact_cli_args_for_diagnostics;
use anyhow::{Context, Result};
use portable_pty::{Child, ChildKiller, CommandBuilder, MasterPty, PtySize};
use std::io::{Read, Write};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tracing::{debug, error, trace, warn};

/// Portable-pty's Unix `ChildKiller` targets only the immediate child. Retain
/// identity-pinned group members so shutdown also reaches command helpers.
#[cfg(unix)]
#[derive(Clone, Debug)]
struct PtyProcessGroupKiller {
    process_group: crate::pty_utils::ResidualPtyProcessGroup,
}

#[cfg(unix)]
impl ChildKiller for PtyProcessGroupKiller {
    fn kill(&mut self) -> std::io::Result<()> {
        self.process_group.terminate()
    }

    fn clone_killer(&self) -> Box<dyn ChildKiller + Send + Sync> {
        Box::new(self.clone())
    }
}

/// Wakes the capture thread's event wait once the wrapped killer returns, so a
/// shutdown never depends on the thread noticing by itself (PTYE-AREQ1).
#[cfg(unix)]
struct WakingKiller {
    inner: Box<dyn ChildKiller + Send + Sync>,
    waker: crate::pty_wait::PtyWaker,
}

#[cfg(unix)]
impl std::fmt::Debug for WakingKiller {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WakingKiller").finish_non_exhaustive()
    }
}

#[cfg(unix)]
impl ChildKiller for WakingKiller {
    fn kill(&mut self) -> std::io::Result<()> {
        let result = self.inner.kill();
        self.waker.wake();
        result
    }

    fn clone_killer(&self) -> Box<dyn ChildKiller + Send + Sync> {
        Box::new(Self {
            inner: self.inner.clone_killer(),
            waker: self.waker.clone(),
        })
    }
}

/// Configuration for PTY session recording
#[derive(Debug, Clone)]
pub struct PtyRecorderConfig {
    /// Initial terminal size
    pub cols: u16,
    pub rows: u16,
    /// Read buffer size for PTY output
    pub read_buffer_size: usize,
    /// Whether to capture input (not implemented in MVP)
    pub capture_input: bool,
    /// Environment variables to set for the spawned process
    pub env_vars: Vec<(String, String)>,
    /// Variables the spawned process must NOT inherit from this one, unless
    /// `env_vars` sets them explicitly. For values that belong to whoever
    /// launched the recorder rather than to the recorded session, e.g. the
    /// per-session variables of the session a daemon was started from (see
    /// the executor launches in `ah-cli`'s `in_vm_local_services`).
    pub env_remove: Vec<String>,
    /// Working directory for the spawned child. When `None`, the child inherits
    /// the launching process's current directory. Setting this per-spawn avoids
    /// mutating the process-global cwd, which is essential for concurrent
    /// spawns (e.g. the remote command-exec daemon serving many overlapping
    /// requests): a shared `set_current_dir` would race across spawns and cause
    /// spurious "failed to spawn child under PTY" errors.
    pub cwd: Option<std::path::PathBuf>,
    /// Whether this recording is **non-interactive** — the launcher's
    /// `--non-interactive` (the agent takes one turn and exits).
    ///
    /// When it is, the child is launched with the prompt-suppressing
    /// environment defaults and auto-flags of
    /// [`crate::non_interactive`]: every command the recording runs inherits
    /// them, which is where the prompts that hang an agent actually appear.
    /// A CI environment says the same thing on its own
    /// ([`crate::non_interactive::recorded_session_is_non_interactive`]), so
    /// `false` here does not by itself mean "interactive".
    pub non_interactive: bool,
    /// The session cgroup's `cgroup.procs` the child joins before it
    /// executes the command (Agent Session Supervision §5, milestone M4).
    /// When set, the PTY child is this executable in
    /// [`ah_proc_contain::session_join`]'s mode, which joins the cgroup and
    /// then executes the command in place, or exits without starting it when
    /// the join fails. Unix only; ignored elsewhere.
    pub session_cgroup_join: Option<std::path::PathBuf>,
}

pub const RECORDED_CHILD_DEFAULT_RUST_LOG: &str = "error";
pub const RECORDED_CHILD_DEFAULT_RUST_BACKTRACE: &str = "0";

fn has_env_var(env_vars: &[(String, String)], key: &str) -> bool {
    env_vars.iter().any(|(name, _)| name.eq_ignore_ascii_case(key))
}

fn ambient_command_trace_env_keys() -> &'static [&'static str] {
    #[cfg(target_os = "linux")]
    {
        &[
            "AH_CMDTRACE_SOCKET",
            "AH_CMDTRACE_LOG",
            "AH_CMDTRACE_SHIM_PATH",
            "AH_CMDTRACE_AH_PATH",
            "LD_PRELOAD",
        ]
    }
    #[cfg(target_os = "macos")]
    {
        &[
            "AH_CMDTRACE_SOCKET",
            "AH_CMDTRACE_LOG",
            "AH_CMDTRACE_SHIM_PATH",
            "AH_CMDTRACE_AH_PATH",
            "DYLD_INSERT_LIBRARIES",
        ]
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        &[
            "AH_CMDTRACE_SOCKET",
            "AH_CMDTRACE_LOG",
            "AH_CMDTRACE_SHIM_PATH",
            "AH_CMDTRACE_AH_PATH",
        ]
    }
}

/// Variables that hold the credential vault's unlock secret for the daemon that
/// launches recorded children. A daemon that must open its vault unattended (an
/// executor opening a credential projection needs `AH_VAULT_PASSPHRASE`) has them
/// in its environment, and the agent it launches runs model-chosen commands: a
/// child that inherited the passphrase could unlock the vault on the same host.
/// They are therefore never inherited, only passed when the caller names them.
fn ambient_vault_secret_env_keys() -> &'static [&'static str] {
    &["AH_VAULT_PASSPHRASE", "AH_VAULT_PASSPHRASE_FILE"]
}

/// Remove the vault unlock secret ([`ambient_vault_secret_env_keys`]) from what
/// `cmd` would inherit from this process, unless the caller named it in
/// `explicit_env`. Every backend that spawns a recorded child through
/// [`std::process::Command`] (the Windows piped backend) calls this, so no spawn
/// path passes the daemon's passphrase on by inheritance; the PTY backend
/// applies the same rule to its own command builder.
// Only the Windows piped backend spawns through `std::process::Command`.
#[cfg(any(windows, test))]
pub(crate) fn withhold_vault_secret_env(
    cmd: &mut std::process::Command,
    explicit_env: &[(String, String)],
) {
    for key in ambient_vault_secret_env_keys() {
        if !has_env_var(explicit_env, key) {
            cmd.env_remove(key);
        }
    }
}

/// The telemetry vendors' credential variables (the presets' defaults and each
/// variable the inherited `[telemetry.otel]` table names,
/// `ah_otel::vendor::credential_env_names_in`) that `cmd`, the recorded command,
/// must not inherit: all of them when it is the agent, none when it is one of
/// Agent Harbor's own processes that export ([`exports_telemetry`]), which
/// withholds them from the agent itself. The agent exports nothing
/// (specs/OpenTelemetry-Observability-Export.md § "Exporter Lifecycle").
pub(crate) fn telemetry_credentials_withheld_from(cmd: &str) -> Vec<String> {
    if exports_telemetry(cmd) {
        return Vec::new();
    }
    ah_otel::vendor::credential_env_names_in(&|name| std::env::var(name).ok())
}

/// Whether the recorded command is an Agent Harbor process that exports and so
/// needs the vendor credentials: `ah` (a recorder's `ah agent start`, which
/// withholds them where it starts the agent) or `llm-api-proxy` (the
/// request-capture wrapper, which withholds them from the agent it starts).
/// Recognised by the executable's name, or as this very executable.
fn exports_telemetry(cmd: &str) -> bool {
    let path = std::path::Path::new(cmd);
    let named = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .is_some_and(|stem| stem == "ah" || stem == "llm-api-proxy");
    named
        || std::env::current_exe()
            .ok()
            .and_then(|own| std::fs::canonicalize(own).ok())
            .zip(std::fs::canonicalize(path).ok())
            .is_some_and(|(own, recorded)| own == recorded)
}

fn should_inherit_ambient_env_var(
    key: &std::ffi::OsStr,
    explicit_env: &[(String, String)],
    withheld: &[String],
) -> bool {
    let Some(key) = key.to_str() else {
        return true;
    };

    !(ambient_command_trace_env_keys().contains(&key)
        || ambient_vault_secret_env_keys().contains(&key)
        || withheld.iter().any(|name| name.eq_ignore_ascii_case(key)))
        || has_env_var(explicit_env, key)
}

/// Add safe logging defaults for a recorded child process.
///
/// PTY-launched children inherit the recorder daemon's ambient environment.
/// Production enrollment services intentionally use verbose daemon logging, but
/// third-party agents can echo user/account metadata at INFO/DEBUG during
/// startup. Pin recorded children back to quiet Rust logging unless the caller
/// explicitly configured a per-recording value.
pub fn apply_recorded_child_logging_defaults(env_vars: &mut Vec<(String, String)>) {
    if !has_env_var(env_vars, "RUST_LOG") {
        env_vars.push((
            "RUST_LOG".to_string(),
            RECORDED_CHILD_DEFAULT_RUST_LOG.to_string(),
        ));
    }
    if !has_env_var(env_vars, "RUST_BACKTRACE") {
        env_vars.push((
            "RUST_BACKTRACE".to_string(),
            RECORDED_CHILD_DEFAULT_RUST_BACKTRACE.to_string(),
        ));
    }
    if !has_env_var(env_vars, "RUST_LIB_BACKTRACE") {
        env_vars.push((
            "RUST_LIB_BACKTRACE".to_string(),
            RECORDED_CHILD_DEFAULT_RUST_BACKTRACE.to_string(),
        ));
    }
}

impl Default for PtyRecorderConfig {
    fn default() -> Self {
        Self {
            cols: 80,
            rows: 24,
            read_buffer_size: 8192,
            capture_input: false,
            env_vars: Vec::new(),
            env_remove: Vec::new(),
            cwd: None,
            non_interactive: false,
            session_cgroup_join: None,
        }
    }
}

/// Events emitted by the PTY recorder
#[derive(Debug, Clone)]
pub enum PtyEvent {
    /// Output data from the PTY
    Data(Vec<u8>),
    /// Terminal was resized
    Resize { cols: u16, rows: u16 },
    /// Child process exited
    Exit {
        code: Option<u32>,
        /// Whether the child died by a signal rather than exiting, when the
        /// platform says so (`false` when it cannot tell). A signal death
        /// reports `code` 1 (portable-pty's `ExitStatus`), so the code alone
        /// does not tell it from an exit with status 1.
        signaled: bool,
    },
    /// Error occurred
    Error(String),
}

/// Whether portable-pty reports `status` as a death by a signal. Its
/// `ExitStatus` keeps the signal private (code 1, the signal's name in a
/// private field) and shows it only through `Display`, as
/// `Terminated by <signal description>`
/// (<https://docs.rs/portable-pty/0.8.1/src/portable_pty/lib.rs.html>), so the
/// prefix is the one place it can be read; the description itself is
/// `strsignal`'s and locale-dependent, so it is not.
pub fn exit_was_signal(status: &portable_pty::ExitStatus) -> bool {
    !status.success() && status.to_string().starts_with("Terminated by ")
}

/// Once the direct child exits, keep polling the PTY briefly for bytes that
/// were already written by the slave but have not become readable yet.
///
/// Child status and PTY readiness are independent kernel observations. A very
/// short command can therefore be reaped while its final output is still in
/// flight to the master. The quiet period preserves the event-ordering
/// contract that all `Data` events precede `Exit`, while remaining bounded if
/// a descendant inherited the slave descriptor and keeps it open.
const PTY_EXIT_DRAIN_QUIET_PERIOD: Duration = Duration::from_millis(100);
const PTY_EXIT_DRAIN_POLL_INTERVAL: Duration = Duration::from_millis(2);
/// The timed path only (targets without a kernel child-exit notification, or
/// when registering one failed): how long the reader waits for output before
/// it checks whether the child exited. The event-driven path
/// ([`crate::pty_wait`]) has no such timer (PTYE-AREQ1).
const PTY_READ_WAIT: Duration = Duration::from_millis(10);
/// The timed path only: how often the top of the capture loop refreshes the
/// residual process group while the child runs. The event-driven path refreshes
/// once, when the child's exit is reported and before the leader is reaped.
#[cfg(unix)]
const RESIDUAL_GROUP_REFRESH_INTERVAL: Duration = Duration::from_millis(250);

/// The most input held for an agent that is not reading it. Far more than
/// anyone types; a write that would exceed it is refused whole.
pub const PTY_INPUT_QUEUE_LIMIT: usize = 1024 * 1024;

/// The most PTY output the reader queues ahead of the consumer, in bytes.
///
/// Past it the reader stops reading the PTY, so the agent's own writes block
/// (kernel backpressure) instead of the backlog growing without bound while a
/// slow consumer renders. Control events (`Exit`, `Resize`, `Error`) are not
/// counted and are never delayed by it, so they wait behind at most this much
/// output.
pub const PTY_DATA_BACKLOG_LIMIT: usize = 2 * 1024 * 1024;

/// How often a reader blocked on a full backlog re-checks that the consumer
/// is still there.
const PTY_BACKLOG_RECHECK: Duration = Duration::from_millis(50);

/// Byte-credit gate between the PTY reader and the consumer of its events.
///
/// The event channel stays unbounded so control events can never block, but
/// the `Data` bytes in it are bounded: the reader [`acquire`](Self::acquire)s
/// credit for a chunk before queueing it, and the consumer
/// [`release`](Self::release)s it once it takes the chunk. The gate only
/// limits anything while a consumer has it enforced
/// ([`enforce`](Self::enforce) until [`disengage`](Self::disengage)): a
/// consumer that never releases (a test draining the channel by hand, or one
/// that has stopped taking events to tear down) would otherwise stall the
/// reader for good.
#[derive(Debug)]
pub struct DataBacklog {
    queued: Mutex<usize>,
    released: std::sync::Condvar,
    enforced: std::sync::atomic::AtomicBool,
    /// Set by [`disengage`](Self::disengage): the gate never limits again.
    disengaged: std::sync::atomic::AtomicBool,
    limit: usize,
}

impl DataBacklog {
    /// A gate that lets `limit` bytes queue once enforced.
    pub fn new(limit: usize) -> Self {
        Self {
            queued: Mutex::new(0),
            released: std::sync::Condvar::new(),
            enforced: std::sync::atomic::AtomicBool::new(false),
            disengaged: std::sync::atomic::AtomicBool::new(false),
            limit,
        }
    }

    /// Start limiting the reader: the consumer promises to `release` what it takes.
    /// Does nothing once disengaged: a consumer attaching after the agent
    /// already ended (Windows' exit watchdog disengages the gate) must not
    /// hold back the agent's last output.
    pub fn enforce(&self) {
        let _queued = self.queued.lock().unwrap_or_else(|e| e.into_inner());
        if !self.disengaged.load(std::sync::atomic::Ordering::SeqCst) {
            self.enforced.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }

    /// Stop limiting the reader, and wake one waiting for credit: the consumer
    /// takes no more events (it is tearing down), and the reader must reach
    /// the PTY's end instead of waiting for credit that will never come back.
    /// It is final: a later [`enforce`](Self::enforce) does nothing.
    pub fn disengage(&self) {
        // Under the lock, so it cannot interleave with `enforce`, and a
        // reader between its check of `enforced` and its wait cannot miss
        // the wake-up.
        let _queued = self.queued.lock().unwrap_or_else(|e| e.into_inner());
        self.disengaged.store(true, std::sync::atomic::Ordering::SeqCst);
        self.enforced.store(false, std::sync::atomic::Ordering::SeqCst);
        self.released.notify_all();
    }

    /// Bytes queued and not yet released.
    pub fn queued_bytes(&self) -> usize {
        *self.queued.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Wait until `len` more bytes may be queued, then count them.
    ///
    /// `while_waiting` runs at every re-check while the queue is full (the
    /// reader's periodic duties go on while it waits) and returns whether the
    /// consumer has gone away. When it has, this returns `false` and nothing
    /// was counted. A chunk larger than the limit is let through once the
    /// queue is empty.
    pub fn acquire(&self, len: usize, mut while_waiting: impl FnMut() -> bool) -> bool {
        if !self.enforced.load(std::sync::atomic::Ordering::SeqCst) {
            return true;
        }
        let mut queued = self.queued.lock().unwrap_or_else(|e| e.into_inner());
        while *queued > 0 && *queued + len > self.limit {
            if while_waiting() {
                return false;
            }
            if !self.enforced.load(std::sync::atomic::Ordering::SeqCst) {
                // Disengaged while waiting: nothing is counted from now on.
                return true;
            }
            queued = self
                .released
                .wait_timeout(queued, PTY_BACKLOG_RECHECK)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        *queued += len;
        true
    }

    /// Give back the credit of `len` bytes the consumer took (saturating:
    /// bytes queued before the gate was enforced were never counted).
    pub fn release(&self, len: usize) {
        if !self.enforced.load(std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        let mut queued = self.queued.lock().unwrap_or_else(|e| e.into_inner());
        *queued = queued.saturating_sub(len);
        self.released.notify_all();
    }
}

/// How the PTY input queue waits for room: `poll(2)` on a duplicate of the
/// master's descriptor (the slave's input queue is the master's write side).
/// Without one it retries after a short sleep.
fn pty_writable_wait(master: &dyn MasterPty) -> WritableWait {
    #[cfg(unix)]
    if let Some(fd) = master.as_raw_fd() {
        // SAFETY: `fd` is the master's open descriptor; F_DUPFD_CLOEXEC returns
        // a new descriptor that this function then owns.
        let duplicate = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 0) };
        if duplicate >= 0 {
            use std::os::fd::FromRawFd;
            // SAFETY: `duplicate` was just returned by fcntl and is owned once.
            return WritableWait::Poll(unsafe { std::os::fd::OwnedFd::from_raw_fd(duplicate) });
        }
        warn!(error = %std::io::Error::last_os_error(), "could not duplicate the PTY master");
    }
    #[cfg(not(unix))]
    let _ = master;
    WritableWait::Retry
}

/// Wait up to `timeout` for the PTY master `fd` to have output to read.
/// Returns early on output, hang-up or error alike; the next read tells which.
#[cfg(unix)]
fn wait_readable(fd: std::os::fd::RawFd, timeout: Duration) {
    let mut pollfd = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: `pollfd` is a valid array of one entry that outlives the call.
    // https://man7.org/linux/man-pages/man2/poll.2.html
    let ready = unsafe { libc::poll(&mut pollfd, 1, timeout.as_millis() as libc::c_int) };
    // A hang-up without output makes poll return at once while reads keep
    // reporting EAGAIN: wait out the period instead of spinning.
    if ready < 0 || (ready > 0 && pollfd.revents & libc::POLLIN == 0) {
        thread::sleep(timeout);
    }
}

#[cfg(unix)]
fn is_closed_pty_error(error: &std::io::Error) -> bool {
    // Linux PTY masters report EIO, rather than EOF, after the final slave
    // descriptor closes. Once the child is known to have exited this is a
    // normal end-of-stream condition, not a recording failure.
    error.raw_os_error() == Some(libc::EIO)
}

#[cfg(not(unix))]
fn is_closed_pty_error(_error: &std::io::Error) -> bool {
    false
}

/// Wait for a Windows process to exit by PID and return its exit code.
///
/// Used by the PTY recorder's child-exit watchdog. ConPTY does not reliably
/// close the master reader when a headless child exits, so the capture thread
/// can block forever in `read()`. This independently observes the OS process
/// handle and lets the recorder shut down promptly.
///
/// Returns `0` if the process handle cannot be opened (already reaped) or the
/// exit code cannot be retrieved — the recorder only needs *that* the child
/// exited, and a missing-handle outcome still means it is gone.
#[cfg(windows)]
fn wait_for_windows_process_exit(pid: u32) -> u32 {
    use winapi::shared::winerror::WAIT_TIMEOUT;
    use winapi::um::handleapi::CloseHandle;
    use winapi::um::processthreadsapi::{GetExitCodeProcess, OpenProcess};
    use winapi::um::synchapi::WaitForSingleObject;
    use winapi::um::winbase::INFINITE;
    use winapi::um::winnt::{PROCESS_QUERY_INFORMATION, SYNCHRONIZE};

    // SAFETY: OpenProcess is a well-formed call; the returned handle (if any)
    // is closed below before this function returns.
    let handle = unsafe { OpenProcess(SYNCHRONIZE | PROCESS_QUERY_INFORMATION, 0, pid) };
    if handle.is_null() {
        return 0;
    }

    // SAFETY: `handle` is a valid process handle obtained above.
    let exit_code = unsafe {
        if WaitForSingleObject(handle, INFINITE) == WAIT_TIMEOUT {
            // INFINITE never times out; treat the impossible case as "exited".
            0
        } else {
            let mut code: u32 = 0;
            if GetExitCodeProcess(handle, &mut code) != 0 {
                code
            } else {
                0
            }
        }
    };
    // SAFETY: `handle` is valid and not used after this call.
    unsafe {
        CloseHandle(handle);
    }
    exit_code
}

/// PTY recorder that spawns a command under a PTY and captures output
///
/// The recorder runs in a background thread and sends events through a channel.
pub struct PtyRecorder {
    /// PTY master handle (shared so resize can be triggered from other threads)
    master: std::sync::Arc<std::sync::Mutex<Box<dyn MasterPty + Send>>>,
    /// Child process handle
    child: Box<dyn Child + Send + Sync>,
    /// Configuration
    config: PtyRecorderConfig,
    /// Event sender
    tx: mpsc::UnboundedSender<PtyEvent>,
    /// Bounds the output bytes queued in the event channel.
    backlog: Arc<DataBacklog>,
    /// Writer for sending input to the PTY: a [`QueuedWriter`], so input the
    /// agent is not reading yet is held in order instead of failing.
    writer: Option<Box<dyn std::io::Write + Send>>,
    /// The input queue's status, kept after the writer is taken.
    input_status: Option<QueuedWriterStatus>,
    /// Members captured while the original PTY leader proves group continuity.
    #[cfg(unix)]
    residual_process_group: Option<crate::pty_utils::ResidualPtyProcessGroup>,
    /// Event-driven wait for the capture thread, registered right after spawn;
    /// `None` where unsupported, which keeps the timed path.
    #[cfg(unix)]
    waiter: Option<crate::pty_wait::PtyWaiter>,
    /// How many times the capture thread's loop turned; tests bound how often
    /// an idle recorder wakes (PTYE-AREQ1).
    #[cfg(test)]
    capture_turns: Arc<std::sync::atomic::AtomicUsize>,
}

/// Handle that allows the caller to resize the PTY while capture is in
/// progress. It sends the resize both to the PTY itself and onto the event
/// channel so downstream consumers see the resize event.
#[derive(Clone)]
pub struct PtyController {
    master: std::sync::Arc<std::sync::Mutex<Box<dyn MasterPty + Send>>>,
    tx: mpsc::UnboundedSender<PtyEvent>,
}

impl PtyController {
    /// Resize the PTY to non-zero dimensions.
    ///
    /// Zero dimensions are rejected before the underlying PTY or event stream
    /// is modified.
    pub fn resize(&self, cols: u16, rows: u16) -> Result<()> {
        crate::validate_terminal_dimensions(cols, rows)?;
        let size = PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        };

        {
            let master = self
                .master
                .lock()
                .map_err(|_| anyhow::anyhow!("failed to lock PTY for resize"))?;
            master.resize(size).context("Failed to resize PTY")?;
        }

        let _ = self.tx.send(PtyEvent::Resize { cols, rows });
        Ok(())
    }

    /// A resizer that holds the event channel only weakly, for a holder that
    /// outlives the capture thread (`RecordingSession`): a strong sender kept
    /// there would stop the channel from ever closing, so a capture thread that
    /// ends without an `Exit` event would leave the recorder waiting forever.
    #[cfg(not(windows))]
    pub(crate) fn downgrade(&self) -> PtyResizer {
        PtyResizer {
            master: std::sync::Arc::clone(&self.master),
            tx: self.tx.downgrade(),
        }
    }
}

/// Tells whether the program in a PTY still reads its terminal line by line.
///
/// A terminal starts in canonical (line) mode: the line discipline echoes
/// what is typed, holds it until a line ends, and turns a carriage return
/// into a line feed (`ICRNL`). An interactive TUI turns canonical mode off
/// once it reads keys itself, which is the moment input typed for it reaches
/// it as typed (<https://man7.org/linux/man-pages/man3/termios.3.html>).
#[derive(Clone)]
pub struct PtyInputModeProbe {
    // Read only where termios exists.
    #[cfg_attr(not(unix), allow(dead_code))]
    master: std::sync::Arc<std::sync::Mutex<Box<dyn MasterPty + Send>>>,
}

impl PtyInputModeProbe {
    /// `Some(true)` while the terminal is in canonical mode, `Some(false)`
    /// once the program reads it key by key, and `None` where that cannot be
    /// told: a platform without termios (Windows' ConPTY) or a failed query.
    pub fn reads_by_line(&self) -> Option<bool> {
        #[cfg(unix)]
        {
            let master = self.master.lock().ok()?;
            let fd = master.as_raw_fd()?;
            let mut termios = std::mem::MaybeUninit::<libc::termios>::uninit();
            // SAFETY: `fd` is the master's open descriptor, and `termios` is
            // valid storage for the one structure tcgetattr writes. On Linux
            // and macOS the master reports the terminal's shared settings.
            if unsafe { libc::tcgetattr(fd, termios.as_mut_ptr()) } != 0 {
                return None;
            }
            // SAFETY: tcgetattr returned 0, so it filled the structure.
            let termios = unsafe { termios.assume_init() };
            Some(termios.c_lflag & libc::ICANON != 0)
        }
        #[cfg(not(unix))]
        {
            None
        }
    }
}

/// [`PtyController`]'s resize, holding the event channel weakly (see
/// [`PtyController::downgrade`]).
pub(crate) struct PtyResizer {
    master: std::sync::Arc<std::sync::Mutex<Box<dyn MasterPty + Send>>>,
    tx: mpsc::WeakUnboundedSender<PtyEvent>,
}

impl PtyResizer {
    /// Resize the PTY to non-zero dimensions, and record the resize while the
    /// event channel is still open.
    pub(crate) fn resize(&self, cols: u16, rows: u16) -> Result<()> {
        crate::validate_terminal_dimensions(cols, rows)?;
        let size = PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        };
        {
            let master = self
                .master
                .lock()
                .map_err(|_| anyhow::anyhow!("failed to lock PTY for resize"))?;
            master.resize(size).context("Failed to resize PTY")?;
        }
        if let Some(tx) = self.tx.upgrade() {
            let _ = tx.send(PtyEvent::Resize { cols, rows });
        }
        Ok(())
    }
}

impl PtyRecorder {
    /// Observe child exit without reaping it until residual process identities
    /// have been captured. On Linux, WNOWAIT leaves the zombie PID in place,
    /// which prevents the child-owned process-group ID from being reused while
    /// the tracker scans reparented group members.
    fn try_wait_after_process_refresh(
        &mut self,
    ) -> std::io::Result<Option<portable_pty::ExitStatus>> {
        #[cfg(target_os = "linux")]
        if let Some(child_pid) = self.child.process_id() {
            // SAFETY: waitid receives a valid positive child PID and an
            // initialized siginfo_t output buffer. WNOWAIT does not reap it.
            let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
            let wait_result = unsafe {
                libc::waitid(
                    libc::P_PID,
                    child_pid,
                    &mut info,
                    libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
                )
            };
            if wait_result == -1 {
                let error = std::io::Error::last_os_error();
                if error.raw_os_error() != Some(libc::ECHILD) {
                    return Err(error);
                }
            } else if unsafe { info.si_pid() } == 0 {
                return Ok(None);
            } else {
                if let Some(process_group) = &self.residual_process_group {
                    process_group.refresh();
                }
                return self.child.try_wait();
            }
        }

        #[cfg(unix)]
        if let Some(process_group) = &self.residual_process_group {
            process_group.refresh();
        }
        self.child.try_wait()
    }

    /// Block until the child can be reaped. With a registered exit
    /// notification the thread sleeps until the kernel reports the exit; without
    /// one (or after it was consumed, when the status is a moment from being
    /// reapable) it re-checks every [`PTY_EXIT_DRAIN_POLL_INTERVAL`].
    #[cfg(unix)]
    fn wait_after_process_refresh(
        &mut self,
        waiter: &mut Option<crate::pty_wait::PtyWaiter>,
    ) -> std::io::Result<portable_pty::ExitStatus> {
        loop {
            if let Some(status) = self.try_wait_after_process_refresh()? {
                return Ok(status);
            }
            match waiter {
                Some(waiter) if waiter.watching_child() => {
                    waiter.wait(None);
                }
                _ => thread::sleep(PTY_EXIT_DRAIN_POLL_INTERVAL),
            }
        }
    }

    #[cfg(not(unix))]
    fn wait_after_process_refresh(&mut self) -> std::io::Result<portable_pty::ExitStatus> {
        loop {
            if let Some(status) = self.try_wait_after_process_refresh()? {
                return Ok(status);
            }
            thread::sleep(PTY_EXIT_DRAIN_POLL_INTERVAL);
        }
    }

    /// Build the fully-configured `CommandBuilder` for a PTY child.
    ///
    /// Split out of [`PtyRecorder::spawn`] so the launch contract can be
    /// asserted without opening a PTY or starting a real agent — the divergence
    /// this guards against produces a child that runs perfectly, in the wrong
    /// directory, so there is nothing else to observe.
    ///
    /// `pub(crate)` so the non-interactive defaults
    /// ([`crate::non_interactive`]) can be asserted against the real launch
    /// this builds, rather than against a copy of the rule.
    pub(crate) fn build_pty_command(
        cmd: &str,
        args: &[String],
        config: &PtyRecorderConfig,
    ) -> CommandBuilder {
        // The non-interactive defaults of `specs/Agent-Anti-Halting.md`
        // § "Proactive Non-Interactive Defaults", applied to this launch:
        // the environment every command the recording runs inherits, and the
        // recorded command's own prompt-suppressing flags. A no-op for an
        // interactive session, and never over a value the caller set.
        let mut args = args.to_vec();
        let mut env_vars = config.env_vars.clone();
        // The PTY child starts with every descriptor above stderr closed, so what
        // the server handed this recorder reaches it through a one-shot socket
        // (`ah_proc_contain::launch_secrets`). The session's registration token
        // goes with them and leaves this recorder, which never spends it.
        #[cfg(unix)]
        if let Some(values) = ah_proc_contain::launch_secrets::handed_on() {
            match ah_proc_contain::launch_secrets::serve_once(values) {
                Ok(socket) => env_vars.push((
                    ah_proc_contain::launch_secrets::SOCKET_ENV.to_string(),
                    socket.to_string_lossy().into_owned(),
                )),
                Err(error) => tracing::warn!(%error, "could not hand the launch's secrets on"),
            }
        }
        crate::non_interactive::apply_non_interactive_launch(
            config.non_interactive,
            cmd,
            &mut args,
            &mut env_vars,
        );
        // The recorded command, which decisions below still read (the
        // telemetry credentials it may export) after `cmd` names the wrapper.
        let recorded_cmd = cmd;
        // The session cgroup is joined by the PTY child itself, after every
        // decision above was made on the recorded command: the wrapper
        // changes only what is executed first, not the command.
        #[cfg(unix)]
        let (cmd, args) = match config.session_cgroup_join.as_deref() {
            Some(procs) => match ah_proc_contain::session_join::wrap(cmd, &args, procs) {
                Ok((program, wrapped)) => (std::borrow::Cow::Owned(program), wrapped),
                Err(error) => {
                    // Fail closed: the join mode without a cgroup exits
                    // without starting anything, and says why.
                    tracing::warn!(%error, "cannot name the session cgroup to the PTY child");
                    (
                        std::borrow::Cow::Borrowed("/proc/self/exe"),
                        vec![ah_proc_contain::session_join::ARGUMENT.to_owned()],
                    )
                }
            },
            None => (std::borrow::Cow::Borrowed(cmd), args),
        };
        // `&*cmd`: a `Cow<str>` on Unix, the borrowed `&str` elsewhere; an
        // `as_ref()` would leave the target type ambiguous on the latter.
        let mut cmd_builder = CommandBuilder::new(&*cmd);
        cmd_builder.args(&args);

        // Prefer an explicit per-spawn cwd (concurrency-safe); fall back to the
        // launching process's cwd only when the caller did not request one.
        // This lets concurrent callers (the remote command-exec daemon) target
        // distinct working directories without racing on the process-global cwd.
        let resolved_cwd = match config.cwd.clone() {
            Some(cwd) => Some(cwd),
            None => std::env::current_dir().ok(),
        };
        if let Some(cwd) = resolved_cwd.as_ref() {
            cmd_builder.cwd(cwd.as_os_str());
        }

        // `CommandBuilder::new` starts with the parent environment. Remove
        // Agent Harbor's own tracing controls unless this recording explicitly
        // requested them; otherwise a nested recorder/test harness can inherit
        // an unrelated LD_PRELOAD/DYLD shim and fail before the PTY child starts.
        // So are the variables this spawn's caller withholds (`env_remove`).
        // The telemetry vendors' credentials stop here unless the recorded
        // command exports itself (`telemetry_credentials_withheld_from`).
        let mut withheld = config.env_remove.clone();
        withheld.extend(telemetry_credentials_withheld_from(recorded_cmd));
        for key in ambient_command_trace_env_keys()
            .iter()
            .chain(ambient_vault_secret_env_keys())
            .copied()
            .chain(withheld.iter().map(String::as_str))
        {
            if !has_env_var(&env_vars, key) {
                cmd_builder.env_remove(key);
            }
        }

        // Inherit the launching process's environment.
        //
        // `CommandBuilder::new` seeds its environment via portable-pty's
        // `get_base_env()`. On Windows that function does NOT simply inherit
        // the parent process environment: it starts from `std::env::vars_os()`
        // but then *overrides* every variable with values read from the
        // `HKLM`/`HKCU` registry `Environment` keys (including `PATH`). Any
        // `PATH` entries injected into the current process at runtime — e.g.
        // the dev-environment toolchain directories prepended by `env.ps1` —
        // are therefore discarded, and PTY-launched children fall back to the
        // stale registry `PATH`.
        //
        // Re-applying every variable from the actual process environment via
        // `env()` overrides the registry-derived base env so the child
        // genuinely inherits the launching process's environment. This is a
        // no-op semantically on Unix (the values match `vars_os`) and fixes
        // the lost-`PATH` bug on Windows.
        for (key, value) in std::env::vars_os() {
            if should_inherit_ambient_env_var(&key, &env_vars, &withheld) {
                cmd_builder.env(key, value);
            }
        }

        // Align `$PWD` with the cwd chosen above.
        //
        // This MUST come after the blanket re-inheritance, which would otherwise
        // restore the launching process's `PWD` on top of it — that ordering is
        // the whole point. The two must agree because the recorded child is
        // routinely a Node/Bun agent CLI that resolves its project root from
        // `$PWD`: `opencode run` measurably bootstraps an instance for `$PWD` as
        // well as for `process.cwd()` and runs the turn in the former (see
        // `ah_core::child_working_dir`). Without this, a recorder launched from
        // directory A but told to record in directory B hands the agent A.
        //
        // `config.env_vars` still wins, applied below: an explicit caller
        // override is a deliberate choice, not an inherited accident.
        if let Some(cwd) = resolved_cwd.as_ref() {
            cmd_builder.env(ah_core::child_working_dir::PWD_ENV, cwd.as_os_str());
        }

        // Set environment variables
        for (key, value) in &env_vars {
            cmd_builder.env(key, value);
        }

        cmd_builder
    }

    /// Spawn a command under a PTY with the given configuration
    ///
    /// Returns a receiver for PTY events and the recorder instance.
    /// Input is written via [`Self::write_input`] or the writer
    /// [`Self::take_writer`] hands out; both queue it ([`PTY_INPUT_QUEUE_LIMIT`]).
    pub fn spawn(
        cmd: &str,
        args: &[String],
        config: PtyRecorderConfig,
    ) -> Result<(Self, mpsc::UnboundedReceiver<PtyEvent>)> {
        crate::validate_terminal_dimensions(config.cols, config.rows)?;
        let pty_system = portable_pty::native_pty_system();

        // Create PTY with specified size
        let pty_size = PtySize {
            rows: config.rows,
            cols: config.cols,
            pixel_width: 0,
            pixel_height: 0,
        };

        let pair = pty_system.openpty(pty_size).context("Failed to create PTY")?;

        let cmd_builder = Self::build_pty_command(cmd, args, &config);
        // Spawn child process
        let child = pair
            .slave
            .spawn_command(cmd_builder)
            .context("Failed to spawn command in PTY")?;

        let diagnostic_args = redact_cli_args_for_diagnostics(args);
        debug!(
            cmd = cmd,
            args = ?diagnostic_args,
            cols = config.cols,
            rows = config.rows,
            "Spawned command in PTY"
        );

        let (tx, rx) = mpsc::unbounded_channel();

        // Take the PTY writer once and put it behind a queue with a delivery
        // thread of its own: `start_capture` makes the master non-blocking, so
        // a direct write fails with EAGAIN whenever the agent leaves its input
        // unread (`specs/ah-agent-record.md` § "Relay guarantees").
        let writer = pair.master.take_writer().ok().map(|writer| {
            QueuedWriter::spawn(
                "ah-pty-input",
                writer,
                pty_writable_wait(pair.master.as_ref()),
                PTY_INPUT_QUEUE_LIMIT,
            )
        });
        debug!("Took PTY writer: {}", writer.is_some());
        let input_status = writer.as_ref().map(QueuedWriter::status);
        let writer = writer.map(|writer| Box::new(writer) as Box<dyn std::io::Write + Send>);

        // Register for the child's exit now, as early as possible: an exit
        // before the capture thread starts is then still reported. A child that
        // is already gone is reported as exited by the first wait.
        #[cfg(unix)]
        let waiter = pair.master.as_raw_fd().and_then(|fd| {
            match crate::pty_wait::PtyWaiter::new(fd, child.process_id()) {
                Ok(waiter) => Some(waiter),
                Err(error) => {
                    if error.kind() != std::io::ErrorKind::Unsupported {
                        warn!(%error, "Event-driven PTY wait unavailable; polling instead");
                    }
                    None
                }
            }
        });

        let master = std::sync::Arc::new(std::sync::Mutex::new(pair.master));

        #[cfg(unix)]
        let residual_process_group = child.process_id().and_then(|pid| {
            match crate::pty_utils::ResidualPtyProcessGroup::capture(pid) {
                Ok(group) => group,
                Err(error) => {
                    warn!(pid, %error, "Could not capture PTY process identities");
                    None
                }
            }
        });

        let recorder = Self {
            master,
            child,
            config,
            tx,
            backlog: Arc::new(DataBacklog::new(PTY_DATA_BACKLOG_LIMIT)),
            writer,
            input_status,
            #[cfg(unix)]
            residual_process_group,
            #[cfg(unix)]
            waiter,
            #[cfg(test)]
            capture_turns: Arc::default(),
        };

        Ok((recorder, rx))
    }

    /// The gate bounding the output queued for the consumer. Hand it to the
    /// consumer ([`RecordingSession::attach_backlog`]) before capture starts.
    pub fn backlog(&self) -> Arc<DataBacklog> {
        self.backlog.clone()
    }

    /// Start capturing PTY output in a background thread
    ///
    /// Returns a join handle that can be used to wait for completion.
    pub fn start_capture(mut self) -> thread::JoinHandle<Result<()>> {
        debug!("start_capture called");
        thread::spawn(move || {
            debug!("PTY recorder thread spawned, starting catch_unwind");
            // Catch panics to prevent silent thread exits
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                debug!("PTY recorder thread entering catch_unwind closure");
                // Initialize PTY reader and set non-blocking mode
                let mut reader = {
                    let master = self.master.lock().expect("master poisoned");

                    // Set master fd to non-blocking mode so reads don't block forever.
                    // This is critical for detecting child exit when the PTY doesn't deliver EOF.
                    // The cloned reader shares the same file description, so it inherits this flag.
                    #[cfg(unix)]
                    if let Some(raw_fd) = master.as_raw_fd() {
                        // SAFETY: We're setting valid flags on an fd we own through the master
                        unsafe {
                            let flags = libc::fcntl(raw_fd, libc::F_GETFL);
                            if flags != -1 {
                                let result =
                                    libc::fcntl(raw_fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
                                if result == 0 {
                                    debug!("Set PTY master to non-blocking mode on fd {}", raw_fd);
                                } else {
                                    debug!("Failed to set non-blocking mode on PTY master");
                                }
                            } else {
                                debug!("Failed to get PTY master flags for non-blocking setup");
                            }
                        }
                    }

                    match master.try_clone_reader() {
                        Ok(r) => r,
                        Err(e) => {
                            error!("Failed to create PTY reader: {}", e);
                            return Err(e);
                        }
                    }
                };
                // The descriptor the reader waits on for output. The master
                // lives as long as `self`, which this thread owns.
                #[cfg(unix)]
                let readable_fd = self.master.lock().ok().and_then(|master| master.as_raw_fd());
                let mut buf = vec![0u8; self.config.read_buffer_size];
                let mut observed_exit_code = None;
                let mut observed_signal = false;
                let mut exit_drain_deadline = None;

                #[cfg(unix)]
                if let Some(process_group) = &self.residual_process_group {
                    process_group.refresh();
                }

                debug!("PTY recorder thread started, entering main loop");
                #[cfg(unix)]
                let mut last_group_refresh = Instant::now();
                // The event-driven wait, when it could be registered. It is the
                // only thing that blocks while the child runs and is silent.
                #[cfg(unix)]
                let mut waiter = self.waiter.take();
                // The last wait reported a hang-up: a read that still finds
                // nothing must not turn into a spin.
                #[cfg(unix)]
                let mut hangup_seen = false;
                // The kernel reported the exit but reading the status failed.
                #[cfg(unix)]
                let mut exit_unreaped = false;

                // Check initial child status
                match self.try_wait_after_process_refresh() {
                    Ok(Some(status)) => {
                        observed_exit_code = Some(status.exit_code());
                        observed_signal = exit_was_signal(&status);
                        exit_drain_deadline = Some(Instant::now() + PTY_EXIT_DRAIN_QUIET_PERIOD);
                        #[cfg(unix)]
                        if let Some(waiter) = waiter.as_mut() {
                            waiter.stop_watching_child();
                        }
                        debug!(
                            "Child already exited at thread start with status: {:?}",
                            status
                        );
                    }
                    Ok(None) => {
                        debug!("Child is running at thread start");
                    }
                    Err(e) => {
                        debug!("Failed to check initial child status: {}", e);
                    }
                }

                loop {
                    #[cfg(test)]
                    self.capture_turns.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    #[cfg(unix)]
                    if waiter.is_none()
                        && last_group_refresh.elapsed() >= RESIDUAL_GROUP_REFRESH_INTERVAL
                    {
                        if let Some(process_group) = &self.residual_process_group {
                            process_group.refresh();
                        }
                        last_group_refresh = Instant::now();
                    }

                    // Try to read from PTY with timeout
                    match reader.read(&mut buf) {
                        Ok(0) => {
                            // EOF - child process likely exited
                            debug!("EOF on PTY reader, checking child status");
                            // Check if child is still alive before exiting
                            match self.try_wait_after_process_refresh() {
                                Ok(Some(status)) => {
                                    observed_exit_code = Some(status.exit_code());
                                    observed_signal = exit_was_signal(&status);
                                    debug!("Child exited with status: {:?}", status);
                                }
                                Ok(None) => {
                                    debug!("Child is still running despite EOF on PTY reader");
                                }
                                Err(e) => {
                                    debug!("Failed to check child status: {}", e);
                                }
                            }
                            break;
                        }
                        Ok(n) => {
                            let data = buf[..n].to_vec();
                            trace!(bytes = n, "Read PTY output");

                            #[cfg(unix)]
                            {
                                hangup_seen = false;
                            }
                            if exit_drain_deadline.is_some() {
                                exit_drain_deadline =
                                    Some(Instant::now() + PTY_EXIT_DRAIN_QUIET_PERIOD);
                            }

                            // Backpressure: stop reading while the consumer is
                            // behind, so the agent blocks on its own write.
                            // The process group is refreshed while it waits,
                            // as the loop would: helpers spawned meanwhile
                            // are pinned before they can be re-parented away.
                            let consumer_gone = || {
                                #[cfg(unix)]
                                if last_group_refresh.elapsed() >= RESIDUAL_GROUP_REFRESH_INTERVAL {
                                    if let Some(process_group) = &self.residual_process_group {
                                        process_group.refresh();
                                    }
                                    last_group_refresh = Instant::now();
                                }
                                self.tx.is_closed()
                            };
                            if !self.backlog.acquire(n, consumer_gone) {
                                debug!("PTY event consumer is gone; stopping the reader");
                                break;
                            }
                            if let Err(e) = self.tx.send(PtyEvent::Data(data)) {
                                debug!(
                                    "Failed to send PTY data event: {}. Main thread may have exited.",
                                    e
                                );
                                break;
                            }
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            if let Some(deadline) = exit_drain_deadline {
                                let now = Instant::now();
                                if now >= deadline {
                                    debug!(
                                        quiet_period_ms = PTY_EXIT_DRAIN_QUIET_PERIOD.as_millis(),
                                        "Finished draining PTY after child exit"
                                    );
                                    break;
                                }

                                // Wait for the final bytes, or for the deadline.
                                #[cfg(unix)]
                                if let Some(waiter) = waiter.as_mut() {
                                    waiter.wait(Some(deadline - now));
                                    continue;
                                }
                                thread::sleep(PTY_EXIT_DRAIN_POLL_INTERVAL.min(deadline - now));
                                continue;
                            }

                            // Event-driven idle wait: block until the PTY has
                            // output, the child exits or a shutdown wakes us.
                            // Nothing here runs on a timer (PTYE-AREQ1).
                            #[cfg(unix)]
                            if let Some(waiter) = waiter.as_mut() {
                                if hangup_seen {
                                    // A hang-up that reads cannot see: wait out
                                    // the period instead of spinning.
                                    thread::sleep(PTY_READ_WAIT);
                                }
                                let wakeup = if exit_unreaped {
                                    // The exit was reported but the status could
                                    // not be read: retry, not wait for an event
                                    // that was already consumed.
                                    thread::sleep(PTY_READ_WAIT);
                                    crate::pty_wait::Wakeup {
                                        child_exited: true,
                                        ..Default::default()
                                    }
                                } else {
                                    waiter.wait(None)
                                };
                                hangup_seen = wakeup.hangup && !wakeup.child_exited;
                                let exit = if wakeup.child_exited {
                                    // The kernel reported the exit: scan the
                                    // group while the zombie leader still pins
                                    // it, then reap.
                                    waiter.stop_watching_child();
                                    if let Some(process_group) = &self.residual_process_group {
                                        process_group.refresh();
                                    }
                                    match self.child.try_wait() {
                                        // The status is a moment from being
                                        // reapable: re-check briefly.
                                        Ok(None) => {
                                            Some(self.wait_after_process_refresh(&mut None))
                                        }
                                        other => other.transpose(),
                                    }
                                } else if wakeup.woken {
                                    self.try_wait_after_process_refresh().transpose()
                                } else {
                                    None
                                };
                                match exit {
                                    Some(Ok(status)) => {
                                        exit_unreaped = false;
                                        observed_exit_code = Some(status.exit_code());
                                        observed_signal = exit_was_signal(&status);
                                        exit_drain_deadline =
                                            Some(Instant::now() + PTY_EXIT_DRAIN_QUIET_PERIOD);
                                        waiter.stop_watching_child();
                                        debug!(
                                            exit_code = ?status.exit_code(),
                                            "Child exited (reported by the kernel)"
                                        );
                                    }
                                    Some(Err(e)) => {
                                        debug!("Failed to check child status: {}", e);
                                        exit_unreaped = wakeup.child_exited || exit_unreaped;
                                        thread::sleep(PTY_READ_WAIT);
                                    }
                                    None => {}
                                }
                                continue;
                            }

                            // No data available - check if child has exited
                            // PTY on some systems may not return EOF when the slave side closes,
                            // so we need to explicitly check if the child process has terminated.
                            match self.try_wait_after_process_refresh() {
                                Ok(Some(status)) => {
                                    observed_exit_code = Some(status.exit_code());
                                    observed_signal = exit_was_signal(&status);
                                    exit_drain_deadline =
                                        Some(Instant::now() + PTY_EXIT_DRAIN_QUIET_PERIOD);
                                    debug!(
                                        exit_code = ?status.exit_code(),
                                        "Child exited while waiting for data (WouldBlock path)"
                                    );
                                    // The child may have exited just before the
                                    // PTY made its final bytes readable. Keep
                                    // polling for a bounded quiet period before
                                    // publishing Exit to consumers.
                                    continue;
                                }
                                Ok(None) => {
                                    // Child still running: wait for output,
                                    // re-checking the child now and then.
                                    #[cfg(unix)]
                                    if let Some(fd) = readable_fd {
                                        wait_readable(fd, PTY_READ_WAIT);
                                        continue;
                                    }
                                    thread::sleep(PTY_READ_WAIT);
                                    continue;
                                }
                                Err(e) => {
                                    debug!("Failed to check child status: {}", e);
                                    // On error, sleep and continue
                                    thread::sleep(PTY_READ_WAIT);
                                    continue;
                                }
                            }
                        }
                        Err(e) if is_closed_pty_error(&e) => {
                            debug!(error = %e, "PTY slave closed");
                            break;
                        }
                        Err(e) => {
                            error!(error = %e, "PTY read error");
                            let _ = self.tx.send(PtyEvent::Error(format!("PTY read error: {}", e)));
                            break;
                        }
                    }
                }

                debug!("PTY recorder thread exiting main loop");

                // `try_wait()` may consume the status on some portable-pty
                // backends. Preserve the first observed status instead of
                // waiting a second time and losing the real exit code.
                //
                // Output is no longer watched (the master reports a hang-up
                // for good once the slave closed); only the child is.
                #[cfg(unix)]
                if let Some(waiter) = waiter.as_mut() {
                    waiter.stop_watching_output();
                }
                let (exit_code, signaled) = match observed_exit_code {
                    Some(code) => (code, observed_signal),
                    None => {
                        #[cfg(unix)]
                        let status = self.wait_after_process_refresh(&mut waiter)?;
                        #[cfg(not(unix))]
                        let status = self.wait_after_process_refresh()?;
                        (status.exit_code(), exit_was_signal(&status))
                    }
                };

                debug!(exit_code = ?exit_code, signaled, "Child process exited");
                let send_result = self.tx.send(PtyEvent::Exit {
                    code: Some(exit_code),
                    signaled,
                });
                debug!("Sent exit event, result: {:?}", send_result);

                Ok(())
            }));

            debug!("Catch_unwind completed, result is_err: {}", result.is_err());

            // Handle panics in the PTY recorder thread
            match result {
                Ok(r) => {
                    debug!("PTY recorder thread completed successfully");
                    r
                }
                Err(panic) => {
                    error!("PTY recorder thread panicked: {:?}", panic);
                    // Send an error event to indicate the thread crashed
                    let send_result = self.tx.send(PtyEvent::Error(format!(
                        "PTY recorder thread panicked: {:?}",
                        panic
                    )));
                    debug!("Sent panic error event, result: {:?}", send_result);
                    Err(anyhow::anyhow!("PTY recorder thread panicked"))
                }
            }
        })
    }

    /// Resize the PTY
    pub fn resize(&mut self, cols: u16, rows: u16) -> Result<()> {
        crate::validate_terminal_dimensions(cols, rows)?;
        let size = PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        };

        {
            let master = self
                .master
                .lock()
                .map_err(|_| anyhow::anyhow!("Failed to lock PTY for resize"))?;
            master.resize(size).context("Failed to resize PTY")?;
        }

        debug!(cols = cols, rows = rows, "Resized PTY");

        let _ = self.tx.send(PtyEvent::Resize { cols, rows });

        Ok(())
    }

    /// Get the PID of the child process spawned in the PTY.
    ///
    /// Returns `None` if the platform/backend doesn't support PID retrieval
    /// or if the child has already exited.
    pub fn child_pid(&self) -> Option<u32> {
        self.child.process_id()
    }

    /// A probe of whether the recorded program still reads its terminal line
    /// by line; it stays usable after capture starts.
    pub fn input_mode_probe(&self) -> PtyInputModeProbe {
        PtyInputModeProbe {
            master: Arc::clone(&self.master),
        }
    }

    /// Return the identity-pinned members of the child-owned process group.
    #[cfg(unix)]
    pub(crate) fn residual_process_group(
        &self,
    ) -> Option<crate::pty_utils::ResidualPtyProcessGroup> {
        self.residual_process_group.clone()
    }

    /// Kill the child process
    pub fn kill(&mut self) -> Result<()> {
        self.child.kill().context("Failed to kill child process")
    }

    /// Start capturing PTY output and return both the thread handle and child killer
    pub fn start_capture_and_get_killer(
        self,
    ) -> (
        thread::JoinHandle<Result<()>>,
        Box<dyn ChildKiller + Send + Sync>,
        PtyController,
    ) {
        // On Unix, terminate identity-pinned PTY members so helper processes
        // cannot survive recorder shutdown. Other platforms retain
        // portable-pty's native child killer.
        #[cfg(unix)]
        let child_killer: Box<dyn ChildKiller + Send + Sync> = {
            let killer: Box<dyn ChildKiller + Send + Sync> = match &self.residual_process_group {
                Some(process_group) => Box::new(PtyProcessGroupKiller {
                    process_group: process_group.clone(),
                }),
                None => self.child.clone_killer(),
            };
            match &self.waiter {
                Some(waiter) => Box::new(WakingKiller {
                    inner: killer,
                    waker: waiter.waker(),
                }),
                None => killer,
            }
        };
        #[cfg(not(unix))]
        let child_killer = self.child.clone_killer();
        let controller = PtyController {
            master: self.master.clone(),
            tx: self.tx.clone(),
        };

        // On Windows, portable-pty's ConPTY backend does not reliably deliver
        // EOF on the master reader when a headless child process exits: the
        // ConPTY keeps the output pipe open, so the capture thread's blocking
        // `read()` never returns and the recorder hangs forever waiting for a
        // `PtyEvent::Exit` that is never produced. (POSIX PTYs deliver EOF or
        // a `WouldBlock` that the loop already handles, so this is a
        // Windows-only hazard.)
        //
        // Spawn a dedicated watchdog that waits on the child process by PID
        // and emits `PtyEvent::Exit` as soon as it terminates. This guarantees
        // the recorder's event loop sees the exit and shuts down even if the
        // capture thread is still blocked in `read()`. The capture thread's
        // own exit detection remains the primary path on POSIX.
        #[cfg(windows)]
        {
            if let Some(pid) = self.child.process_id() {
                let watchdog_tx = self.tx.clone();
                let backlog = self.backlog.clone();
                thread::spawn(move || {
                    let exit_code = wait_for_windows_process_exit(pid);
                    debug!(
                        pid,
                        exit_code, "Windows child-exit watchdog observed process exit"
                    );
                    // The reader may be waiting for credit with the agent's
                    // last output unread: free it, and give it a head start
                    // of one exit drain period to forward that output before
                    // `Exit` is queued. A fixed delay, not a quiet period: a
                    // reader slower than that can still forward output after
                    // `Exit`, as it could before the gate existed.
                    backlog.disengage();
                    thread::sleep(PTY_EXIT_DRAIN_QUIET_PERIOD);
                    let _ = watchdog_tx.send(PtyEvent::Exit {
                        code: Some(exit_code),
                        signaled: false,
                    });
                });
            }
        }

        // Both public entry points share one capture implementation so output
        // draining and Data-before-Exit ordering cannot drift between them.
        let handle = self.start_capture();

        (handle, child_killer, controller)
    }

    /// Extract the PTY writer for direct use. Each `write` is queued whole
    /// and returns at once; it fails only when the queue is full or the PTY
    /// has closed.
    pub fn take_writer(&mut self) -> Option<Box<dyn std::io::Write + Send>> {
        self.writer.take()
    }

    /// The PTY input queue: how much input waits for the agent to read it.
    pub fn input_status(&self) -> Option<QueuedWriterStatus> {
        self.input_status.clone()
    }

    /// Write input to the PTY
    pub fn write_input(&mut self, data: &[u8]) -> Result<()> {
        if let Some(ref mut writer) = self.writer {
            writer.write_all(data).context("Failed to write to PTY")?;
            writer.flush().context("Failed to flush PTY writer")?;
            Ok(())
        } else {
            // Try to get a writer if we don't have one
            let mut writer = {
                let master = self
                    .master
                    .lock()
                    .map_err(|_| anyhow::anyhow!("Failed to lock PTY master for write_input"))?;
                master.take_writer()?
            };
            writer.write_all(data).context("Failed to write to PTY")?;
            writer.flush().context("Failed to flush PTY writer")?;
            // Store it for future use
            self.writer = Some(writer);
            Ok(())
        }
    }
}

/// Terminal state tracker using vt100
///
/// Maintains the terminal grid state and tracks which rows have been modified.
/// Recording session that combines PTY capture with .ahr file writing
pub struct RecordingSession {
    /// PTY writer for direct input writing
    pub pty_writer: Arc<std::sync::Mutex<Option<Box<dyn std::io::Write + Send>>>>,
    /// PTY recorder thread handle
    recorder_thread: Option<thread::JoinHandle<Result<()>>>,
    /// A joined capture failure cannot become success on a subsequent retry.
    retirement_capture_error: Option<String>,
    /// Windows piped readers remain owned even if their coordinator panics.
    #[cfg(windows)]
    auxiliary_capture_threads: Option<Arc<Mutex<Vec<thread::JoinHandle<()>>>>>,
    /// Child killer for terminating the process
    child_killer: Option<Box<dyn ChildKiller + Send + Sync>>,
    /// Identity-pinned members captured while the PTY leader proves ownership.
    /// Normal completion uses them to synchronize teardown of surviving helpers.
    #[cfg(unix)]
    residual_process_group: Option<crate::pty_utils::ResidualPtyProcessGroup>,
    /// Event receiver
    rx: mpsc::UnboundedReceiver<PtyEvent>,
    /// Credit for the output bytes taken from `rx` (see [`DataBacklog`]).
    backlog: Option<Arc<DataBacklog>>,
    /// Resizes the local PTY (`None` when the PTY is not local: a remote
    /// session, a piped Windows child, or a test session).
    pty_control: Option<PtyResizer>,
    /// AHR file writer (None when no output file is specified)
    writer: Option<Arc<Mutex<AhrWriter>>>,
    /// Terminal state tracker (unified with display state)
    recording_terminal_state: Option<std::rc::Rc<std::cell::RefCell<crate::TerminalState>>>,
    /// Event fusion buffer for correlating snapshots with session events.
    /// When present, snapshot notifications are routed through the buffer
    /// for correlation with session watcher events before being written.
    fusion_buffer: Option<EventFusionBuffer>,
    /// The session's OpenTelemetry span bridge, when attached
    /// ([`Self::attach_telemetry`]).
    telemetry: Option<crate::telemetry::RecorderTelemetry>,
    /// The session's overload-resume rule (HD-AREQ6), which every session
    /// event the recorder writes passes through ([`Self::overload_resume`]).
    overload_resume: crate::overload_resume::OverloadResumeMonitor,
    /// The clickable-identifier annotation stage
    /// (`specs/Clickable-Identifiers.md` § "The annotation stage"). When
    /// present, the grid is annotated after PTY output and the batches it
    /// yields are appended to the AHR after the `RecData` (as `RecAgentEvent`
    /// records), so replay reproduces the marks. `None` disables the feature
    /// so ordinary recordings stay byte-identical.
    annotation: Option<AnnotationHook>,
    /// Monotonic event index for the span records the stage emits.
    link_event_idx: std::sync::atomic::AtomicU32,
    /// Counts every write to the agent's PTY for the upgrade input rule
    /// ([`crate::input_gate`]); `None` unless an upgrade driver installed one.
    input_gate: Option<Arc<crate::input_gate::InputGate>>,
    /// The channel through which [`Self::signal_supervisor`] asks the
    /// recorded command supervisor to stop
    /// ([`ah_proc_contain::command_supervisor::StopChannel`]); `None` when the
    /// recorded process is not a supervisor that was handed one.
    #[cfg(unix)]
    supervisor_stop: Option<ah_proc_contain::command_supervisor::StopChannel>,
}

impl RecordingSession {
    /// Create a new recording session
    pub fn new(
        pty_writer: Option<Box<dyn std::io::Write + Send>>,
        recorder_handle: thread::JoinHandle<Result<()>>,
        child_killer: Box<dyn ChildKiller + Send + Sync>,
        rx: mpsc::UnboundedReceiver<PtyEvent>,
        writer: Option<AhrWriter>,
        recording_terminal_state: Option<std::rc::Rc<std::cell::RefCell<crate::TerminalState>>>,
    ) -> Self {
        let writer_arc = writer.map(|w| Arc::new(Mutex::new(w)));

        // Write initial resize record to establish terminal dimensions at start of recording
        if let Some(ref writer) = writer_arc {
            let ts = now_ns();
            // Use dimensions from recording_terminal_state if available, otherwise default
            let (rows, cols) = if let Some(ref rts) = recording_terminal_state {
                let rts = rts.borrow();
                rts.dimensions()
            } else {
                (80, 24) // fallback dimensions (rows, cols)
            };
            let record = Record::Resize(RecResize::new(ts, cols, rows));
            if let Err(e) = writer.lock().unwrap().append_record(record) {
                error!(error = %e, "Failed to write initial resize record");
            }
        }

        let session = Self {
            pty_writer: Arc::new(std::sync::Mutex::new(pty_writer)),
            recorder_thread: Some(recorder_handle),
            retirement_capture_error: None,
            #[cfg(windows)]
            auxiliary_capture_threads: None,
            child_killer: Some(child_killer),
            #[cfg(unix)]
            residual_process_group: None,
            rx,
            pty_control: None,
            writer: writer_arc,
            recording_terminal_state,
            fusion_buffer: None,
            telemetry: None,
            overload_resume: crate::overload_resume::OverloadResumeMonitor::default(),
            annotation: None,
            link_event_idx: std::sync::atomic::AtomicU32::new(0),
            input_gate: None,
            backlog: None,
            #[cfg(unix)]
            supervisor_stop: None,
        };
        debug!(
            "RecordingSession created with PTY writer: {:?}",
            session.pty_writer.lock().unwrap().is_some()
        );
        session
    }

    /// Keep the handle that resizes this session's local PTY.
    #[cfg(not(windows))]
    pub(crate) fn set_pty_control(&mut self, control: &PtyController) {
        self.pty_control = Some(control.downgrade());
    }

    /// Resize this session's PTY to `cols` x `rows`, which sends the agent
    /// `SIGWINCH` (TSIZE-AREQ5, `specs/WebUI-Terminal-Size.md`). `Ok(false)`
    /// when the PTY is not local, so there is nothing here to resize.
    pub fn resize_pty(&self, cols: u16, rows: u16) -> Result<bool> {
        match &self.pty_control {
            Some(control) => control.resize(cols, rows).map(|()| true),
            None => Ok(false),
        }
    }

    /// Retain identity-pinned PTY members for deterministic post-exit cleanup.
    #[cfg(unix)]
    pub(crate) fn set_residual_process_group(
        &mut self,
        process_group: crate::pty_utils::ResidualPtyProcessGroup,
    ) {
        self.residual_process_group = Some(process_group);
    }

    /// Install the clickable-identifier annotation stage.
    ///
    /// From then on the recorder's grid is annotated after PTY output (at
    /// most once per coalescing interval; [`Self::annotation_deadline`]) and
    /// the batches the stage yields are appended to the AHR as `RecAgentEvent`
    /// records after the `RecData`, and sent to the sink of
    /// [`Self::set_annotation_sink`] when there is one. A recording that keeps
    /// no terminal model for a viewer gets one of `rows` x `cols` for the
    /// stage.
    pub fn set_annotation_stage(&mut self, stage: SharedAnnotationStage, rows: u16, cols: u16) {
        let own_grid = self
            .recording_terminal_state
            .is_none()
            .then(|| crate::TerminalState::new(rows.max(1), cols.max(1)));
        self.annotation = Some(AnnotationHook {
            stage,
            own_grid,
            sink: None,
        });
    }

    /// Also send every batch the stage yields to `sink` (the session's event
    /// stream), in the order it is written to the AHR.
    pub fn set_annotation_sink(
        &mut self,
        sink: mpsc::UnboundedSender<ah_rest_api_contract::SessionEvent>,
    ) {
        if let Some(hook) = self.annotation.as_mut() {
            hook.sink = Some(sink);
        }
    }

    /// The annotation stage, when one is installed: the recorder's event path
    /// annotates outgoing events with the same instance.
    pub fn annotation_stage(&self) -> Option<SharedAnnotationStage> {
        self.annotation.as_ref().map(|hook| Arc::clone(&hook.stage))
    }

    /// When a coalesced annotation run of the grid is due, if one is pending.
    pub fn annotation_deadline(&self) -> Option<Instant> {
        let hook = self.annotation.as_ref()?;
        lock_stage(&hook.stage).deadline()
    }

    /// Run the annotation stage over the grid if a run is due, and write what
    /// it yields.
    pub fn run_due_annotation(&self) -> Result<()> {
        let events =
            self.with_annotation_grid(|stage, grid| stage.run_if_due(grid, Instant::now()));
        self.write_span_events(events.unwrap_or_default())
    }

    /// Annotate an outgoing session event's text and write the batches the
    /// stage yields right after it (the event itself is written by the
    /// caller first).
    pub fn annotate_event(&self, event: &ah_rest_api_contract::SessionEvent) -> Result<()> {
        let Some(hook) = self.annotation.as_ref() else {
            return Ok(());
        };
        let events = lock_stage(&hook.stage).annotate_event(event);
        self.write_span_events(events)
    }

    /// Annotate a session event that was fed to the fusion buffer under
    /// `tool_use_id` ([`Self::feed_session_event`]). A viewer places a batch
    /// only on an event it has already seen (`specs/Clickable-Identifiers.md`
    /// § "Source-map format"), so while the buffer holds the event behind its
    /// pending tool call the batches are fed after it under the same id, and
    /// the buffer writes them right after the event. Otherwise they are
    /// written at once, as [`Self::annotate_event`] writes them. The live sink
    /// gets them at once either way: the live stream is not held.
    pub fn annotate_fed_event(
        &mut self,
        event: &ah_rest_api_contract::SessionEvent,
        tool_use_id: Option<&str>,
    ) -> Result<()> {
        let held = match (tool_use_id, self.fusion_buffer.as_ref()) {
            (Some(id), Some(buf)) => buf.is_holding(id),
            _ => false,
        };
        if !held {
            return self.annotate_event(event);
        }
        let Some(hook) = self.annotation.as_ref() else {
            return Ok(());
        };
        let batches = lock_stage(&hook.stage).annotate_event(event);
        for batch in batches {
            match serde_json::to_vec(&batch) {
                Ok(payload) => self.feed_session_event(
                    tool_use_id,
                    crate::format::session_event_kind_tag(&batch),
                    payload,
                    false,
                )?,
                Err(e) => warn!(error = %e, "Failed to serialize an identifier-span event"),
            }
            if let Some(sink) = self.annotation.as_ref().and_then(|hook| hook.sink.as_ref()) {
                // A closed sink means the event stream ended; the AHR keeps
                // the batch.
                let _ = sink.send(batch);
            }
        }
        Ok(())
    }

    /// The `LinkSpans` spans of every terminal line the recorder's grid still
    /// holds (screen and scrollback), at their absolute line indices: what a
    /// viewer opened on the finished recording places by line.
    pub fn held_terminal_link_spans(&self) -> Vec<ah_rest_api_contract::LinkSpan> {
        self.with_annotation_grid(|stage, grid| stage.link_spans_for_held_lines(grid))
            .unwrap_or_default()
    }

    /// Call `f` with the stage and the grid it annotates.
    fn with_annotation_grid<R>(
        &self,
        f: impl FnOnce(&mut crate::AnnotationStage, &crate::TerminalState) -> R,
    ) -> Option<R> {
        let hook = self.annotation.as_ref()?;
        let mut stage = lock_stage(&hook.stage);
        match (&hook.own_grid, &self.recording_terminal_state) {
            (Some(grid), _) => Some(f(&mut stage, grid)),
            (None, Some(state)) => Some(f(&mut stage, &state.borrow())),
            (None, None) => None,
        }
    }

    /// Feed PTY output to the stage's grid (when it keeps its own) and the
    /// stage, and return the batches it yields now.
    fn annotate_output(&mut self, data: &[u8]) -> Vec<ah_rest_api_contract::SessionEvent> {
        let Some(hook) = self.annotation.as_mut() else {
            return Vec::new();
        };
        if let Some(grid) = hook.own_grid.as_mut() {
            grid.process_data(data);
        }
        let mut stage = lock_stage(&hook.stage);
        match (&hook.own_grid, &self.recording_terminal_state) {
            (Some(grid), _) => stage.on_pty_output(data, grid, Instant::now()),
            (None, Some(state)) => stage.on_pty_output(data, &state.borrow(), Instant::now()),
            (None, None) => Vec::new(),
        }
    }

    /// Append the stage's batches to the AHR (each under its event-kind tag)
    /// and send them to the sink.
    fn write_span_events(&self, events: Vec<ah_rest_api_contract::SessionEvent>) -> Result<()> {
        if events.is_empty() {
            return Ok(());
        }
        let ts = now_ns();
        for event in events {
            match serde_json::to_vec(&event) {
                Ok(payload) => {
                    let idx =
                        self.link_event_idx.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    self.append_record(Record::AgentEvent(RecAgentEvent::new(
                        ts,
                        idx,
                        crate::format::session_event_kind_tag(&event),
                        payload,
                    )))?;
                }
                Err(e) => warn!(error = %e, "Failed to serialize an identifier-span event"),
            }
            if let Some(sink) = self.annotation.as_ref().and_then(|hook| hook.sink.as_ref()) {
                // A closed sink means the event stream ended; the AHR keeps
                // the batch.
                let _ = sink.send(event);
            }
        }
        Ok(())
    }

    /// Run a pending annotation of the grid now: the recording is ending.
    fn flush_annotation(&self) -> Result<()> {
        let events = self.with_annotation_grid(|stage, grid| stage.flush(grid));
        self.write_span_events(events.unwrap_or_default())
    }

    /// Get the current global byte offset from the AHR writer
    pub fn current_byte_offset(&self) -> u64 {
        self.writer.as_ref().map(|w| w.lock().unwrap().global_byte_off()).unwrap_or(0)
    }

    /// Enable the event fusion buffer with the given configuration.
    ///
    /// When enabled, snapshot notifications are routed through the fusion buffer
    /// for correlation with session watcher events. This produces richer AHR
    /// records that link snapshots to the agent events that triggered them.
    pub fn enable_fusion_buffer(&mut self, config: FusionConfig) {
        debug!("Enabling event fusion buffer");
        let mut buffer = EventFusionBuffer::new(config);
        if let Some(telemetry) = &self.telemetry {
            buffer.attach_telemetry(telemetry.clone());
        }
        self.fusion_buffer = Some(buffer);
    }

    /// Attach the session's OpenTelemetry span bridge
    /// (`specs/OpenTelemetry-Observability-Export.md`): the fusion buffer
    /// (now or once enabled) reports every registered snapshot to it, and
    /// [`Self::telemetry`] hands it to the code that records session and
    /// command-trace events.
    pub fn attach_telemetry(&mut self, telemetry: crate::telemetry::RecorderTelemetry) {
        if let Some(buffer) = self.fusion_buffer.as_mut() {
            buffer.attach_telemetry(telemetry.clone());
        }
        self.telemetry = Some(telemetry);
    }

    /// The session's span bridge, when attached.
    pub fn telemetry(&self) -> Option<&crate::telemetry::RecorderTelemetry> {
        self.telemetry.as_ref()
    }

    /// The session's overload-resume rule (HD-AREQ6,
    /// [`crate::overload_resume`]): the writer of a session event runs it
    /// through [`crate::overload_resume::OverloadResumeMonitor::observe`] and
    /// writes the episode event it returns.
    pub fn overload_resume(&self) -> &crate::overload_resume::OverloadResumeMonitor {
        &self.overload_resume
    }

    /// Run `rule` as the session's overload-resume rule: the recorder
    /// builds it under the launcher's `[anti_halting.overload_resume]` and
    /// shares it (by cloning) with the parts that read it, the silence
    /// policy among them. Called once, before the first session event is
    /// written: it replaces the rule, and with it anything the default one
    /// had observed.
    pub fn set_overload_resume(&mut self, rule: crate::overload_resume::OverloadResumeMonitor) {
        self.overload_resume = rule;
    }

    /// Feed a session event into the fusion buffer from an external source
    /// (e.g., the session watcher in ah-agents).
    ///
    /// Returns records to write to the AHR file if correlation completes.
    /// The caller is responsible for writing these records.
    pub fn feed_session_event(
        &mut self,
        tool_use_id: Option<&str>,
        event_kind_tag: u8,
        payload: Vec<u8>,
        expects_snapshot: bool,
    ) -> Result<()> {
        if let Some(ref mut buf) = self.fusion_buffer {
            let output =
                buf.register_session_event(tool_use_id, event_kind_tag, payload, expects_snapshot);
            self.write_fusion_output(output)?;
        }
        Ok(())
    }

    /// Register an expected event from the LLM proxy in the fusion buffer.
    pub fn register_expected_event(
        &mut self,
        tool_use_id: &str,
        tool_name: &str,
        event_index: u32,
    ) {
        if let Some(ref mut buf) = self.fusion_buffer {
            buf.register_expected_event(tool_use_id, tool_name, event_index);
        }
    }

    /// Flush timed-out pending items from the fusion buffer.
    ///
    /// Should be called periodically (e.g., every second) to ensure events
    /// that have been waiting too long for their counterpart are emitted.
    pub fn flush_fusion_timed_out(&mut self) -> Result<()> {
        if let Some(ref mut buf) = self.fusion_buffer {
            let output = buf.flush_timed_out();
            self.write_fusion_output(output)?;
        } else if let Some(telemetry) = &self.telemetry {
            // The fusion buffer expires commands with its own timeout.
            telemetry.expire_commands(FusionConfig::default().correlation_timeout);
        }
        Ok(())
    }

    /// Flush all remaining items from the fusion buffer (called at session end).
    pub fn flush_fusion_all(&mut self) -> Result<()> {
        if let Some(ref mut buf) = self.fusion_buffer {
            let output = buf.flush_all();
            self.write_fusion_output(output)?;
        }
        Ok(())
    }

    /// Write all records from a FusionOutput to the AHR writer.
    fn write_fusion_output(&self, output: FusionOutput) -> Result<()> {
        if output.is_empty() {
            return Ok(());
        }
        for record in output.records {
            self.append_record(record)?;
        }
        Ok(())
    }

    /// Append a record to the AHR writer
    pub fn append_record(&self, record: Record) -> Result<()> {
        if let Some(writer) = &self.writer {
            writer.lock().unwrap().append_record(record)
        } else {
            Ok(())
        }
    }

    /// Append a record to the AHR writer and immediately flush/sync to disk
    ///
    /// This ensures the record is durably written before returning.
    /// Used for critical records like snapshots where synchronous writes are required.
    pub fn append_record_sync(&self, record: Record) -> Result<()> {
        if let Some(writer) = &self.writer {
            writer.lock().unwrap().append_record_sync(record)
        } else {
            Ok(())
        }
    }

    /// Flush an idle pending AHR block when its configured age budget expires.
    /// Recording event loops call this from a timer because no subsequent PTY
    /// event may arrive to trigger [`AhrWriter::append_record`]'s time check.
    pub fn flush_recording_if_due(&self) -> Result<bool> {
        if let Some(writer) = &self.writer {
            writer.lock().unwrap().flush_if_due()
        } else {
            Ok(false)
        }
    }

    /// Deadline of the current pending AHR block, if recording is enabled and
    /// the writer has buffered records.
    pub fn recording_flush_deadline(&self) -> Option<std::time::Instant> {
        self.writer
            .as_ref()
            .and_then(|writer| writer.lock().unwrap().pending_flush_deadline())
    }

    /// Process PTY events and write to .ahr file
    ///
    /// This should be called in a loop until it returns None (child exited).
    /// Receive the next PTY event from the channel (without processing it)
    pub async fn next_event(&mut self) -> Option<PtyEvent> {
        let event = self.rx.recv().await;
        self.release_backlog(&event);
        event
    }

    fn release_backlog(&self, event: &Option<PtyEvent>) {
        if let (Some(backlog), Some(PtyEvent::Data(data))) = (&self.backlog, event) {
            backlog.release(data.len());
        }
    }

    /// Bound the output the reader queues for this session: the session
    /// returns the gate's credit as it takes events, so the reader waits
    /// (and the agent with it) while the consumer is behind.
    pub fn attach_backlog(&mut self, backlog: Arc<DataBacklog>) {
        backlog.enforce();
        self.backlog = Some(backlog);
    }

    /// The session takes no more events: let the PTY reader run to the end of
    /// the output instead of waiting for credit (see [`DataBacklog::disengage`]).
    fn disengage_backlog(&self) {
        if let Some(backlog) = &self.backlog {
            backlog.disengage();
        }
    }

    /// Output bytes queued and not yet taken (0 without an attached gate).
    pub fn pending_bytes(&self) -> usize {
        self.backlog.as_ref().map_or(0, |b| b.queued_bytes())
    }

    /// Events the PTY reader has queued that the consumer has not taken yet.
    pub fn pending_events(&self) -> usize {
        self.rx.len()
    }

    /// Kill the child process
    pub fn kill_child(&mut self) -> Result<()> {
        if let Some(ref mut killer) = self.child_killer {
            killer.kill().context("Failed to kill child process")
        } else {
            Ok(())
        }
    }

    /// Keep the stop channel the recorded command supervisor was started
    /// with, so [`Self::signal_supervisor`] writes each request to it.
    #[cfg(unix)]
    pub fn set_supervisor_stop_channel(
        &mut self,
        channel: ah_proc_contain::command_supervisor::StopChannel,
    ) {
        self.supervisor_stop = Some(channel);
    }

    /// Ask the recorded command supervisor (PTY leader `supervisor_pid`) to
    /// stop with `signal` (`SIGTERM`, `SIGHUP`, or `SIGUSR1` to hurry): the
    /// request goes to its stop channel first, when it has one, and then the
    /// signal, which wakes it ([`crate::pty_utils::signal_pty_supervisor`]).
    /// Without the channel the supervisor reads the signal's sender instead,
    /// which Darwin may misreport for a signal that waited while blocked
    /// (`ah_proc_contain::command_supervisor` § Stop requests).
    #[cfg(unix)]
    pub fn signal_supervisor(
        &self,
        supervisor_pid: u32,
        signal: libc::c_int,
    ) -> std::io::Result<()> {
        if let Some(channel) = &self.supervisor_stop {
            channel.request(signal)?;
        }
        crate::pty_utils::signal_pty_supervisor(supervisor_pid, signal)
    }

    /// Count every later write to the agent's PTY in `gate` (the upgrade
    /// input rule, [`crate::input_gate`]).
    pub fn set_input_gate(&mut self, gate: Arc<crate::input_gate::InputGate>) {
        self.input_gate = Some(gate);
    }

    /// Write input to the PTY (for interactive use during recording). With the
    /// writer [`PtyRecorder::take_writer`] hands out, `data` is queued whole,
    /// in order, and delivered once the agent reads; this fails only when the
    /// queue is full or the PTY has closed, and never blocks.
    pub fn write_input(&mut self, data: &[u8]) -> Result<()> {
        // Counted before the write: the upgrade fence must see a write that
        // has begun (`crate::input_gate`).
        if let Some(gate) = &self.input_gate {
            gate.note_input();
        }
        if let Ok(mut writer_opt) = self.pty_writer.lock() {
            if let Some(ref mut writer) = *writer_opt {
                writer.write_all(data)?;
                writer.flush()?;
                debug!("Wrote {} bytes directly to PTY", data.len());
                Ok(())
            } else {
                debug!("No PTY writer available for input");
                Ok(())
            }
        } else {
            debug!("Failed to lock PTY writer");
            Ok(())
        }
    }

    /// Component-test access to the same owned capability, so a failed
    /// readiness assertion cannot strand the real fixture command.
    #[cfg(test)]
    pub(crate) fn test_child_killer(&self) -> Option<Box<dyn ChildKiller + Send + Sync>> {
        self.child_killer.as_ref().map(|killer| killer.clone_killer())
    }

    /// Inject failures at the kill boundary while retaining the actual command
    /// capability inside the wrapper. Not available to production callers.
    #[cfg(test)]
    pub(crate) fn test_wrap_child_killer(
        &mut self,
        wrap: impl FnOnce(Box<dyn ChildKiller + Send + Sync>) -> Box<dyn ChildKiller + Send + Sync>,
    ) {
        self.child_killer = self.child_killer.take().map(wrap);
    }

    /// Hold an extra real writer reference to exercise finalization failure.
    /// Tests must drop it after observing the error; it is not command evidence.
    #[cfg(test)]
    pub(crate) fn test_writer_reference(&self) -> Option<Arc<Mutex<AhrWriter>>> {
        self.writer.clone()
    }

    /// Write bytes directly to the PTY writer (used by vt100 callbacks)
    pub fn write_bytes(&self, bytes: &[u8]) {
        if let Ok(mut writer_opt) = self.pty_writer.lock() {
            if let Some(ref mut writer) = *writer_opt {
                let _ = writer.write_all(bytes);
                let _ = writer.flush();
            }
        }
    }

    /// Write formatted string directly to the PTY writer
    pub fn write_fmt(&self, s: &str) {
        self.write_bytes(s.as_bytes());
    }

    /// The text the terminal shows now, without formatting or scrollback; empty
    /// when the recording keeps no terminal model. The activity record reads the
    /// idle prompt from it (Live-Upgrades.md § Generic signals).
    pub fn visible_text(&self) -> String {
        self.recording_terminal_state
            .as_ref()
            .map(|state| state.borrow().visible_text())
            .unwrap_or_default()
    }

    /// [`Self::visible_text`] with the same text, dim cells blank, beside it;
    /// both empty when the recording keeps no terminal model. The draft is read
    /// from it (Live-Upgrades.md § Safe checkpoint, "Capture").
    pub fn visible_texts(&self) -> crate::screen_snapshot::ScreenText {
        self.recording_terminal_state
            .as_ref()
            .map(|state| state.borrow().visible_texts())
            .unwrap_or_default()
    }

    /// Get current terminal features for input encoding
    pub fn term_features(&self) -> crate::TermFeatures {
        self.recording_terminal_state.as_ref().unwrap().borrow().term_features()
    }

    /// Process a PTY event through the pipeline: AHR writer -> TerminalState
    pub fn process_pty_event(&mut self, event: PtyEvent) -> Result<()> {
        match event {
            PtyEvent::Data(data) => {
                let ts = now_ns();

                // Get current byte offset from AHR writer
                let start_byte_off = self.current_byte_offset();

                // Process through VT100 parser with callbacks if we have recording terminal state
                // The parser in TerminalState already has callbacks set up for DSR and mode changes
                if let Some(ref rts) = self.recording_terminal_state {
                    rts.borrow_mut().process_data(&data);
                }

                // The annotation stage reads the grid the chunk produced; its
                // batches follow the RecData so replay reproduces the marks.
                let span_events = self.annotate_output(&data);

                // Write to .ahr file
                let record = Record::Data(RecData::new(ts, start_byte_off, data));
                self.append_record(record)?;

                self.write_span_events(span_events)?;
            }
            PtyEvent::Resize { cols, rows } => {
                crate::validate_terminal_dimensions(cols, rows)
                    .context("Refusing invalid PTY resize event")?;
                let ts = now_ns();

                // Update TerminalState if available
                if let Some(ref rts) = self.recording_terminal_state {
                    rts.borrow_mut().resize(cols, rows);
                }
                if let Some(hook) = self.annotation.as_mut() {
                    if let Some(grid) = hook.own_grid.as_mut() {
                        grid.resize(cols, rows);
                    }
                    lock_stage(&hook.stage).on_resize();
                }

                // Write resize record
                let record = Record::Resize(RecResize::new(ts, cols, rows));
                self.append_record(record)?;
            }
            PtyEvent::Exit { .. } | PtyEvent::Error(_) => {
                // These are handled at a higher level
                return Ok(());
            }
        }

        Ok(())
    }

    /// Process a snapshot event through the pipeline.
    ///
    /// When the fusion buffer is enabled, the snapshot is routed through it
    /// for correlation with session file events before being written to AHR.
    /// When disabled, the snapshot is written directly (legacy behavior).
    ///
    /// The `tool_use_id` parameter enables correlation when available — it's
    /// extracted from the expected event that preceded this snapshot. When
    /// `None`, the snapshot is written immediately without correlation.
    pub fn process_snapshot_event(
        &mut self,
        snapshot_id: u64,
        label: Option<&str>,
        ts_ns: u64,
    ) -> Result<()> {
        self.process_snapshot_event_with_correlation(
            snapshot_id,
            label,
            ts_ns,
            None,
            0, // observed_event_idx: not resolved
        )
    }

    /// Process a snapshot event with tool_use_id correlation.
    ///
    /// This is the correlation-aware variant of [`process_snapshot_event`]. When
    /// a `tool_use_id` is provided, the snapshot can be correlated with session
    /// file events (e.g., ToolUse entries) via an [`EventFusionBuffer`].
    ///
    /// If `tool_use_id` is `None`, this behaves identically to
    /// [`process_snapshot_event`] (no correlation, observed_event_idx = 0).
    ///
    /// The `observed_event_idx` parameter allows the caller to supply the index
    /// from a completed fusion correlation. Pass `0` when correlation hasn't
    /// been resolved yet.
    ///
    /// [`EventFusionBuffer`]: crate::event_fusion::EventFusionBuffer
    pub fn process_snapshot_event_with_correlation(
        &mut self,
        snapshot_id: u64,
        label: Option<&str>,
        ts_ns: u64,
        tool_use_id: Option<&str>,
        observed_event_idx: u32,
    ) -> Result<()> {
        self.process_snapshot_event_with_event_indices(
            snapshot_id,
            label,
            ts_ns,
            tool_use_id,
            None,
            observed_event_idx,
        )
    }

    /// Process a snapshot event with explicit expected/observed event indices.
    pub fn process_snapshot_event_with_event_indices(
        &mut self,
        snapshot_id: u64,
        label: Option<&str>,
        ts_ns: u64,
        tool_use_id: Option<&str>,
        expected_event_idx: Option<u32>,
        observed_event_idx: u32,
    ) -> Result<()> {
        // Get current byte offset from the session
        let current_offset = self.current_byte_offset();

        // Update TerminalState with snapshot if available
        if let Some(ref rts) = self.recording_terminal_state {
            let mut snapshot = crate::AhrSnapshot::new(ts_ns)
                .with_pty_byte_offset(current_offset)
                .with_snapshot_id(snapshot_id);
            if let Some(l) = label {
                snapshot = snapshot.with_label(l.to_string());
            }
            rts.borrow_mut().record_snapshot(snapshot);
        }

        if let (Some(id), Some(buf)) = (tool_use_id, self.fusion_buffer.as_mut()) {
            let output = buf.register_snapshot_with_metadata(
                id,
                snapshot_id,
                current_offset,
                SnapshotTriggerSource::Shim,
                label,
                expected_event_idx,
            );
            self.write_fusion_output(output)?;
            debug!(
                snapshot_id = snapshot_id,
                tool_use_id = %id,
                observed_event_idx = observed_event_idx,
                "Recorded snapshot through event fusion buffer"
            );
            return Ok(());
        }

        // Without a fusion buffer (whose registration does it otherwise),
        // the snapshot still brackets the traced commands' spans. Id 0 is a
        // pending snapshot whose id is not known yet.
        if snapshot_id != 0 {
            if let Some(telemetry) = &self.telemetry {
                telemetry.snapshot_registered(snapshot_id);
            }
        }

        // Write snapshot record to AHR file with event correlation
        let snapshot_record = RecSnapshot::new(
            ts_ns,
            snapshot_id,
            current_offset,
            expected_event_idx,
            observed_event_idx,
            label.unwrap_or_default().to_string(),
        );
        self.append_record_sync(Record::Snapshot(snapshot_record))?;

        if let Some(id) = tool_use_id {
            debug!(
                snapshot_id = snapshot_id,
                tool_use_id = %id,
                observed_event_idx = observed_event_idx,
                "Recorded snapshot with tool_use_id correlation"
            );
        }

        Ok(())
    }

    /// Finalize the recording session
    pub async fn finalize(self) -> Result<()> {
        self.finalize_inner().await
    }

    /// Finalize an owned terminal without detaching capture threads. The owner
    /// bounds its wait without cancelling this future, retaining the process
    /// and capture capabilities until they genuinely finish.
    pub(crate) async fn retire_capture(&mut self) -> Result<Option<String>> {
        // No more events are taken from here on: a reader waiting for credit
        // would otherwise never finish.
        self.disengage_backlog();
        // Keep the actual handle here across awaits and errors. In particular,
        // cancellation must not detach a blocking join task that owns the handle.
        while self.recorder_thread.as_ref().is_some_and(|handle| !handle.is_finished()) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        self.capture_failure_observed();
        if self.retirement_capture_error.is_some() {
            // The capture coordinator can fail before root exit. Its retained
            // killer remains authoritative (strict Windows: exact Job + waits;
            // Unix: qualified identity-pinned known members, never a PID sweep).
            self.kill_child().context("Failed to retire command after capture failure")?;
        }
        #[cfg(windows)]
        if let Some(readers) = &self.auxiliary_capture_threads {
            if let Err(error) = join_capture_readers(readers) {
                self.retirement_capture_error.get_or_insert_with(|| format!("{error:#}"));
            }
        }
        // Do not take/drop the identity-pinned tracker on a failed attempt.
        // This is a qualified snapshot of known members, not escape-proof
        // containment. Its absence is surfaced separately by the caller.
        #[cfg(unix)]
        if let Some(process_group) = &self.residual_process_group {
            process_group.terminate().context("Failed to retire tracked PTY members")?;
        }
        #[cfg(unix)]
        {
            self.residual_process_group = None;
        }
        Ok(self.retirement_capture_error.clone())
    }

    /// Observe an actually joined capture failure even when a surviving child's
    /// pipe writers keep the event channel open. Never infer failure from EOF.
    pub(crate) fn capture_failure_observed(&mut self) -> bool {
        if self.recorder_thread.as_ref().is_some_and(thread::JoinHandle::is_finished) {
            if let Some(handle) = self.recorder_thread.take() {
                let joined = handle
                    .join()
                    .map_err(|error| anyhow::anyhow!("Owned recorder thread panicked: {error:?}"))
                    .and_then(|result| result);
                if let Err(error) = joined {
                    self.retirement_capture_error = Some(format!("{error:#}"));
                }
            }
        }
        self.retirement_capture_error.is_some()
    }

    #[cfg(windows)]
    pub(crate) fn set_auxiliary_capture_threads(
        &mut self,
        readers: Arc<Mutex<Vec<thread::JoinHandle<()>>>>,
    ) {
        self.auxiliary_capture_threads = Some(readers);
    }

    /// Whether the Unix backend acquired any identity-pinned descendant tracker.
    /// A present tracker only covers discovered members, not arbitrary escapes.
    #[cfg(unix)]
    pub(crate) fn has_residual_tracker(&self) -> bool {
        self.residual_process_group.is_some()
    }

    async fn finalize_inner(mut self) -> Result<()> {
        // No more events are taken from here on: free a reader waiting for
        // credit, or it would hold the join below until its timeout.
        self.disengage_backlog();

        // A coalesced annotation run may still be pending for the last output.
        if let Err(error) = self.flush_annotation() {
            warn!(%error, "Failed to write the last annotation batches");
        }

        // Wait for the recorder (PTY capture) thread to finish.
        //
        // The capture thread normally exits on its own once the child closes
        // the PTY. On Windows, however, ConPTY may keep the master reader
        // blocked in `read()` even after the child process has exited (see the
        // child-exit watchdog in `start_capture_and_get_killer`). In that
        // situation the recorder's event loop has already observed
        // `PtyEvent::Exit` via the watchdog and the recording is complete, but
        // a plain `join()` here would hang forever on the stuck thread.
        //
        // Join with a bounded wait: the capture thread is detached if it does
        // not finish promptly. The recording payload has already been written
        // (the capture thread only forwards PTY bytes through the event
        // channel; it does not own the AHR writer), so dropping the handle is
        // safe — the orphaned thread is reclaimed when the process exits.
        if let Some(handle) = self.recorder_thread.take() {
            let (done_tx, done_rx) = std::sync::mpsc::channel();
            let join_thread = thread::spawn(move || {
                let _ = done_tx.send(handle.join());
            });
            match done_rx.recv_timeout(Duration::from_secs(5)) {
                Ok(join_result) => {
                    let _ = join_thread.join();
                    join_result
                        .map_err(|e| anyhow::anyhow!("Recorder thread panicked: {:?}", e))??;
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    debug!(
                        "Recorder capture thread did not finish within timeout; \
                         detaching it (child already exited)"
                    );
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    let _ = join_thread.join();
                }
            }
        }

        #[cfg(unix)]
        if let Some(process_group) = self.residual_process_group.take() {
            process_group
                .terminate()
                .context("Failed to terminate residual PTY process group")?;
        }

        // Finalize writer (only if writer exists)
        if let Some(writer_arc) = self.writer {
            let writer = Arc::try_unwrap(writer_arc)
                .map_err(|_| anyhow::anyhow!("Writer still has references"))?
                .into_inner()
                .unwrap();
            writer.finalize()?;
        }

        Ok(())
    }
}

/// The annotation stage as a [`RecordingSession`] runs it.
struct AnnotationHook {
    stage: SharedAnnotationStage,
    /// The stage's grid, when the recording keeps no terminal model of its
    /// own (the headless passthrough recorder).
    own_grid: Option<crate::TerminalState>,
    /// Where the stage's batches go besides the AHR: the session's event
    /// stream.
    sink: Option<mpsc::UnboundedSender<ah_rest_api_contract::SessionEvent>>,
}

/// Lock the stage. A panic while it was held leaves it consistent for
/// lookups (each update is applied whole or not at all), so a poisoned lock
/// is taken over rather than ending the recording.
fn lock_stage(stage: &SharedAnnotationStage) -> std::sync::MutexGuard<'_, crate::AnnotationStage> {
    stage.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Join every retained piped reader, reporting panics only after all owned
/// handles have been consumed. The shared owner survives coordinator unwinding.
#[cfg(windows)]
pub(crate) fn join_capture_readers(
    readers: &Arc<Mutex<Vec<thread::JoinHandle<()>>>>,
) -> Result<()> {
    let mut failure = None;
    loop {
        let handle = readers.lock().unwrap_or_else(|error| error.into_inner()).pop();
        let Some(handle) = handle else {
            break;
        };
        if let Err(error) = handle.join() {
            failure.get_or_insert_with(|| anyhow::anyhow!("Piped reader panicked: {error:?}"));
        }
    }
    match failure {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TerminalState;

    #[test]
    fn backlog_holds_the_reader_past_the_limit_until_the_consumer_takes_output() {
        let backlog = Arc::new(DataBacklog::new(100));
        backlog.enforce();
        assert!(backlog.acquire(60, || false));
        assert!(backlog.acquire(40, || false));
        let waiting = backlog.clone();
        let reader = thread::spawn(move || waiting.acquire(10, || false));
        thread::sleep(Duration::from_millis(150));
        assert!(
            !reader.is_finished(),
            "the reader must wait while the queue is full"
        );
        assert_eq!(backlog.queued_bytes(), 100);
        backlog.release(60);
        assert!(reader.join().unwrap());
        assert_eq!(backlog.queued_bytes(), 50);
    }

    #[test]
    fn a_reader_waiting_for_credit_keeps_doing_its_periodic_duties() {
        let backlog = Arc::new(DataBacklog::new(10));
        backlog.enforce();
        assert!(backlog.acquire(10, || false));
        let waiting = backlog.clone();
        let rechecks = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = rechecks.clone();
        let reader = thread::spawn(move || {
            waiting.acquire(5, || {
                counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                false
            })
        });
        // Poll with a generous deadline: a loaded host may run the waiting
        // thread late, but it must keep re-checking.
        let deadline = Instant::now() + Duration::from_secs(30);
        while rechecks.load(std::sync::atomic::Ordering::SeqCst) < 3 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        let seen = rechecks.load(std::sync::atomic::Ordering::SeqCst);
        assert!(
            seen >= 3,
            "the waiting reader ran its duties only {seen} times in 30 s"
        );
        assert!(
            !reader.is_finished(),
            "the reader must still wait while the queue is full"
        );
        backlog.release(10);
        assert!(reader.join().unwrap());
    }

    #[test]
    fn backlog_lets_a_chunk_larger_than_the_limit_through_an_empty_queue() {
        let backlog = DataBacklog::new(100);
        backlog.enforce();
        assert!(backlog.acquire(500, || false));
    }

    #[test]
    fn backlog_gives_up_when_the_consumer_is_gone() {
        let backlog = DataBacklog::new(10);
        backlog.enforce();
        assert!(backlog.acquire(10, || false));
        assert!(!backlog.acquire(5, || true));
        assert_eq!(backlog.queued_bytes(), 10);
    }

    #[test]
    fn backlog_does_not_limit_until_a_consumer_enforces_it() {
        let backlog = DataBacklog::new(10);
        assert!(backlog.acquire(1_000, || false));
        assert_eq!(backlog.queued_bytes(), 0);
        backlog.release(1_000);
    }

    #[test]
    fn disengaging_the_backlog_frees_a_reader_waiting_for_credit() {
        let backlog = Arc::new(DataBacklog::new(10));
        backlog.enforce();
        assert!(backlog.acquire(10, || false));
        let waiting = backlog.clone();
        let reader = thread::spawn(move || waiting.acquire(5, || false));
        thread::sleep(Duration::from_millis(150));
        assert!(
            !reader.is_finished(),
            "the reader must wait while the queue is full"
        );
        backlog.disengage();
        let started = Instant::now();
        while !reader.is_finished() && started.elapsed() < Duration::from_secs(5) {
            thread::sleep(Duration::from_millis(5));
        }
        assert!(
            reader.is_finished(),
            "a disengaged gate must free the waiting reader"
        );
        assert!(reader.join().unwrap());
        // Nothing is counted once disengaged, and enforcing again does not
        // bring the limit back.
        backlog.enforce();
        assert!(backlog.acquire(1_000, || false));
        assert_eq!(backlog.queued_bytes(), 10);
    }

    /// NI-OD5: a recorder tells an agent killed by a signal from one that
    /// exited with status 1, which portable-pty reports alike as code 1.
    /// Read from a real child killed by `SIGKILL` and from one that exits 1,
    /// through portable-pty's own `From<std::process::ExitStatus>`.
    #[cfg(unix)]
    #[test]
    fn test_ni_od5_a_signal_death_is_told_from_an_exit_with_status_one() {
        let status_of = |script: &str| {
            let status =
                std::process::Command::new("sh").args(["-c", script]).status().expect("run sh");
            portable_pty::ExitStatus::from(status)
        };
        let killed = status_of("kill -KILL $$");
        assert_eq!(killed.exit_code(), 1, "the code alone cannot tell");
        assert!(super::exit_was_signal(&killed), "{killed}");
        let exited = status_of("exit 1");
        assert!(!super::exit_was_signal(&exited), "{exited}");
        assert!(!super::exit_was_signal(&status_of("exit 0")));
    }

    fn write_test_log(test_name: &str, contents: &str) -> std::path::PathBuf {
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system time should be after Unix epoch")
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "ah-recorder-pty-{test_name}-{}-{timestamp}.log",
            std::process::id(),
        ));
        std::fs::write(&path, contents).expect("write test log");
        path
    }

    #[cfg(unix)]
    #[test]
    fn spawn_rejects_zero_dimensions_before_starting_child() {
        let temp = tempfile::tempdir().expect("create PTY validation fixture");
        let marker = temp.path().join("child-started");
        let config = PtyRecorderConfig {
            cols: 0,
            rows: 24,
            env_vars: vec![(
                "AH_ZERO_SIZE_MARKER".to_string(),
                marker.to_string_lossy().into_owned(),
            )],
            ..Default::default()
        };

        let result = PtyRecorder::spawn(
            "sh",
            &[
                "-c".to_string(),
                "touch \"$AH_ZERO_SIZE_MARKER\"".to_string(),
            ],
            config,
        );
        let marker_exists = marker.exists();
        let outcome = match &result {
            Ok(_) => "result=Ok(recorder)".to_string(),
            Err(error) => format!("result=Err({error:#})"),
        };
        let log_path = write_test_log(
            "spawn-rejects-zero-dimensions-before-starting-child",
            &format!(
                "cols=0\nrows=24\nmarker={}\nmarker_exists={marker_exists}\n{outcome}\n",
                marker.display()
            ),
        );
        let log_size = std::fs::metadata(&log_path).expect("stat PTY validation test log").len();
        let failure_context = format!("log={} ({log_size} bytes)", log_path.display());
        let error = match result {
            Ok(_) => panic!("zero-width PtyRecorder configuration succeeded; {failure_context}"),
            Err(error) => error,
        };

        assert_eq!(
            error.to_string(),
            "invalid terminal dimensions 0x24: columns must be greater than zero",
            "{failure_context}"
        );
        assert!(
            !marker.exists(),
            "invalid PTY configuration spawned its child; {failure_context}"
        );
    }

    #[test]
    fn recording_session_rejects_zero_resize_before_terminal_state() {
        #[derive(Debug)]
        struct MockChildKiller;

        impl portable_pty::ChildKiller for MockChildKiller {
            fn kill(&mut self) -> std::io::Result<()> {
                Ok(())
            }

            fn clone_killer(&self) -> Box<dyn portable_pty::ChildKiller + Send + Sync> {
                Box::new(MockChildKiller)
            }
        }

        let recorder_handle = std::thread::spawn(|| Ok(()));
        let (tx, rx) = mpsc::unbounded_channel();
        drop(tx);
        let terminal_state = std::rc::Rc::new(std::cell::RefCell::new(TerminalState::new(24, 80)));
        let mut session = RecordingSession::new(
            None,
            recorder_handle,
            Box::new(MockChildKiller),
            rx,
            None,
            Some(terminal_state.clone()),
        );

        let result = session.process_pty_event(PtyEvent::Resize { cols: 0, rows: 40 });
        let dimensions = terminal_state.borrow().dimensions();
        let error = result.as_ref().err().map(|error| format!("{error:#}"));
        let log_path = write_test_log(
            "recording-session-rejects-zero-resize-before-terminal-state",
            &format!(
                "event=Resize {{ cols: 0, rows: 40 }}\nresult={error:?}\ndimensions={dimensions:?}\n"
            ),
        );
        let log_size = std::fs::metadata(&log_path)
            .expect("stat recording-session resize test log")
            .len();
        let failure_context = format!("log={} ({log_size} bytes)", log_path.display());

        assert!(
            result.is_err(),
            "zero resize was accepted; {failure_context}"
        );
        assert_eq!(
            error.as_deref(),
            Some(
                "Refusing invalid PTY resize event: invalid terminal dimensions 0x40: columns must be greater than zero"
            ),
            "{failure_context}"
        );
        assert_eq!(dimensions, (24, 80), "{failure_context}");
    }

    /// A child can be reaped before its final PTY bytes become readable. The
    /// capture loop must drain those bytes before publishing the exit event or
    /// late session followers will receive an empty backlog for fast commands.
    #[cfg(unix)]
    #[test]
    fn fast_child_output_is_delivered_before_exit() {
        const ITERATIONS: usize = 32;
        let mut log = String::new();

        for iteration in 0..ITERATIONS {
            let marker = format!("fast-child-output-{iteration}");
            let config = PtyRecorderConfig::default();
            let (recorder, mut rx) = PtyRecorder::spawn(
                "sh",
                &["-c".to_string(), format!("printf '%s' '{marker}'")],
                config,
            )
            .expect("spawn fast PTY child");
            let (capture, _killer, _controller) = recorder.start_capture_and_get_killer();
            let mut output = Vec::new();
            let mut exit_code = None;

            while let Some(event) = rx.blocking_recv() {
                match event {
                    PtyEvent::Data(data) => output.extend_from_slice(&data),
                    PtyEvent::Exit { code, .. } => {
                        exit_code = code;
                        break;
                    }
                    PtyEvent::Error(error) => {
                        log.push_str(&format!("iteration={iteration} error={error}\n"));
                    }
                    PtyEvent::Resize { .. } => {}
                }
            }

            capture
                .join()
                .expect("PTY capture thread must not panic")
                .expect("PTY capture must succeed");
            let output = String::from_utf8_lossy(&output);
            log.push_str(&format!(
                "iteration={iteration} exit_code={exit_code:?} output={output:?}\n"
            ));

            if exit_code != Some(0) || !output.contains(&marker) {
                let log_path = write_test_log("fast-child-output-is-delivered-before-exit", &log);
                panic!(
                    "fast PTY child output was lost before exit; log={} ({} bytes)",
                    log_path.display(),
                    std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or_default()
                );
            }
        }

        let _ = write_test_log("fast-child-output-is-delivered-before-exit", &log);
    }

    /// Hang guard for the process-group fixtures below: how long they wait
    /// for a shell to report its background child, and for a killed child to
    /// disappear. Both normally take milliseconds.
    #[cfg(unix)]
    const PROCESS_GROUP_FIXTURE_HANG_GUARD: Duration = Duration::from_secs(30);

    /// An idle recorder wakes only when something happens (PTYE-AREQ1): while
    /// the child runs and is silent the capture thread neither turns its loop
    /// nor scans the process group on a timer. The polling loop turned 100
    /// times a second here and scanned the group at every turn on macOS.
    #[cfg(unix)]
    #[test]
    fn an_idle_recorder_does_essentially_no_work() {
        let (recorder, _events) = PtyRecorder::spawn(
            "sh",
            &["-c".to_string(), "exec sleep 30".to_string()],
            PtyRecorderConfig::default(),
        )
        .expect("spawn a quiet PTY child");
        let group = recorder.residual_process_group().expect("the child leads its process group");
        let turns = Arc::clone(&recorder.capture_turns);
        let (capture, mut killer, _controller) = recorder.start_capture_and_get_killer();
        // Let the thread start and settle, then watch a quiet window.
        thread::sleep(Duration::from_millis(500));
        let turns_before = turns.load(std::sync::atomic::Ordering::Relaxed);
        let refreshes_before = group.refreshes.load(std::sync::atomic::Ordering::Relaxed);
        let quiet = Duration::from_secs(3);
        thread::sleep(quiet);
        let turned = turns.load(std::sync::atomic::Ordering::Relaxed) - turns_before;
        let refreshed =
            group.refreshes.load(std::sync::atomic::Ordering::Relaxed) - refreshes_before;
        killer.kill().expect("terminate the quiet child");
        capture
            .join()
            .expect("PTY capture thread must not panic")
            .expect("PTY capture must finish after the child is killed");
        assert!(
            turned <= 2,
            "the capture loop turned {turned} times in a quiet {quiet:?} (polling does ~300)"
        );
        assert_eq!(
            refreshed, 0,
            "the capture loop scanned the process group {refreshed} times in a quiet {quiet:?}"
        );
    }

    /// Collect events until `Exit` (inclusive) or `timeout`; returns what was
    /// seen and whether `Exit` arrived. Polls the channel only in the test.
    #[cfg(unix)]
    fn collect_until_exit(
        events: &mut mpsc::UnboundedReceiver<PtyEvent>,
        timeout: Duration,
    ) -> (Vec<PtyEvent>, bool) {
        let deadline = Instant::now() + timeout;
        let mut seen = Vec::new();
        while Instant::now() < deadline {
            match events.try_recv() {
                Ok(event) => {
                    let exited = matches!(event, PtyEvent::Exit { .. });
                    seen.push(event);
                    if exited {
                        return (seen, true);
                    }
                }
                Err(mpsc::error::TryRecvError::Empty) => thread::sleep(Duration::from_millis(2)),
                Err(mpsc::error::TryRecvError::Disconnected) => break,
            }
        }
        (seen, false)
    }

    #[cfg(unix)]
    fn data_of(events: &[PtyEvent]) -> String {
        let bytes: Vec<u8> = events
            .iter()
            .filter_map(|event| match event {
                PtyEvent::Data(data) => Some(data.clone()),
                _ => None,
            })
            .flatten()
            .collect();
        String::from_utf8_lossy(&bytes).into_owned()
    }

    /// Output written after an idle stretch is delivered, all of it before
    /// `Exit`, and nothing follows `Exit`.
    #[cfg(unix)]
    #[test]
    fn output_after_a_quiet_stretch_precedes_exit() {
        let (recorder, mut events) = PtyRecorder::spawn(
            "sh",
            &[
                "-c".to_string(),
                "printf one; sleep 0.4; printf two; sleep 0.4; printf three; exit 5".to_string(),
            ],
            PtyRecorderConfig::default(),
        )
        .expect("spawn the child");
        let (capture, _killer, _controller) = recorder.start_capture_and_get_killer();
        let (seen, exited) = collect_until_exit(&mut events, Duration::from_secs(10));
        capture.join().expect("no panic").expect("capture succeeds");
        assert!(exited, "no Exit event; saw {seen:?}");
        assert_eq!(data_of(&seen), "onetwothree");
        assert!(
            matches!(seen.last(), Some(PtyEvent::Exit { code: Some(5), .. })),
            "{seen:?}"
        );
        assert!(events.try_recv().is_err(), "an event followed Exit");
    }

    /// A child that exits while a descendant still holds the slave open gives
    /// no EOF: the exit is reported from the kernel's exit notification, after
    /// the bounded quiet period, and the descendant's group is still reachable.
    #[cfg(unix)]
    #[test]
    fn exit_is_reported_while_a_descendant_holds_the_slave() {
        let (recorder, mut events) = PtyRecorder::spawn(
            "sh",
            &[
                "-c".to_string(),
                "sleep 60 & echo started; exit 7".to_string(),
            ],
            PtyRecorderConfig::default(),
        )
        .expect("spawn the child");
        let (capture, mut killer, _controller) = recorder.start_capture_and_get_killer();
        let started = Instant::now();
        let (seen, exited) = collect_until_exit(&mut events, Duration::from_secs(10));
        let elapsed = started.elapsed();
        assert!(exited, "no Exit event; saw {seen:?}");
        assert!(data_of(&seen).contains("started"), "{seen:?}");
        assert!(
            matches!(seen.last(), Some(PtyEvent::Exit { code: Some(7), .. })),
            "{seen:?}"
        );
        assert!(elapsed < Duration::from_secs(3), "Exit took {elapsed:?}");
        capture.join().expect("no panic").expect("capture succeeds");
        killer.kill().expect("terminate the descendant");
    }

    /// A child that exits before the capture thread starts (so before its
    /// first wait) still yields its output and exit status.
    #[cfg(unix)]
    #[test]
    fn a_child_that_exited_before_capture_started_is_reported() {
        let (recorder, mut events) = PtyRecorder::spawn(
            "sh",
            &["-c".to_string(), "printf early; exit 3".to_string()],
            PtyRecorderConfig::default(),
        )
        .expect("spawn the child");
        thread::sleep(Duration::from_millis(500));
        let (capture, _killer, _controller) = recorder.start_capture_and_get_killer();
        let (seen, exited) = collect_until_exit(&mut events, Duration::from_secs(10));
        capture.join().expect("no panic").expect("capture succeeds");
        assert!(exited, "no Exit event; saw {seen:?}");
        assert_eq!(data_of(&seen), "early");
        assert!(
            matches!(seen.last(), Some(PtyEvent::Exit { code: Some(3), .. })),
            "{seen:?}"
        );
    }

    /// Killing an idle recorded child ends the capture promptly with `Exit`.
    #[cfg(unix)]
    #[test]
    fn shutdown_while_idle_ends_the_capture_promptly() {
        let (recorder, mut events) = PtyRecorder::spawn(
            "sh",
            &["-c".to_string(), "exec sleep 60".to_string()],
            PtyRecorderConfig::default(),
        )
        .expect("spawn the child");
        let (capture, mut killer, _controller) = recorder.start_capture_and_get_killer();
        thread::sleep(Duration::from_millis(400));
        let started = Instant::now();
        killer.kill().expect("terminate the child");
        let (seen, exited) = collect_until_exit(&mut events, Duration::from_secs(10));
        capture.join().expect("no panic").expect("capture succeeds");
        assert!(exited, "no Exit event; saw {seen:?}");
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "took {:?}",
            started.elapsed()
        );
    }

    /// While the child is idle, a resize reaches the event stream and the
    /// PTY, and injected input reaches the child (and its echo the stream),
    /// without waiting for any timer.
    #[cfg(unix)]
    #[test]
    fn resize_and_input_work_while_the_recorder_is_idle() {
        let (mut recorder, mut events) =
            PtyRecorder::spawn("cat", &[], PtyRecorderConfig::default()).expect("spawn cat");
        let mut writer = recorder.take_writer().expect("a PTY writer");
        let (capture, mut killer, controller) = recorder.start_capture_and_get_killer();
        thread::sleep(Duration::from_millis(400));

        controller.resize(100, 30).expect("resize while idle");
        let started = Instant::now();
        writer.write_all(b"ping\n").expect("queue input");
        writer.flush().expect("flush input");
        let mut seen = Vec::new();
        while Instant::now() - started < Duration::from_secs(5) {
            match events.try_recv() {
                Ok(event) => seen.push(event),
                Err(_) => thread::sleep(Duration::from_millis(2)),
            }
            if seen.iter().any(|e| {
                matches!(
                    e,
                    PtyEvent::Resize {
                        cols: 100,
                        rows: 30
                    }
                )
            }) && data_of(&seen).contains("ping")
            {
                break;
            }
        }
        assert!(
            seen.iter().any(|e| matches!(
                e,
                PtyEvent::Resize {
                    cols: 100,
                    rows: 30
                }
            )),
            "no Resize event; saw {seen:?}"
        );
        assert!(
            data_of(&seen).contains("ping"),
            "input was not echoed; saw {seen:?}"
        );
        killer.kill().expect("terminate cat");
        let (_, exited) = collect_until_exit(&mut events, Duration::from_secs(10));
        capture.join().expect("no panic").expect("capture succeeds");
        assert!(exited);
    }

    /// Linux without `pidfd_open` (kernels before 5.3: ENOSYS; seccomp
    /// profiles that deny it: EPERM) keeps the timed path (PTYE-AREQ2): the
    /// recorder still starts, delivers all output before `Exit`, reports the
    /// status, and a shutdown of an idle child still ends it. The syscall's
    /// failure is injected (`fail_pidfd_open_on_this_thread`): a test host
    /// cannot otherwise produce either condition.
    #[cfg(target_os = "linux")]
    #[test]
    fn without_pidfd_open_the_recorder_falls_back_to_the_timed_path() {
        for errno in [libc::ENOSYS, libc::EPERM] {
            crate::pty_wait::fail_pidfd_open_on_this_thread(Some(errno));
            let spawned = PtyRecorder::spawn(
                "sh",
                &[
                    "-c".to_string(),
                    "printf one; sleep 0.3; printf two; exit 4".to_string(),
                ],
                PtyRecorderConfig::default(),
            );
            let idle = PtyRecorder::spawn(
                "sh",
                &["-c".to_string(), "exec sleep 60".to_string()],
                PtyRecorderConfig::default(),
            );
            crate::pty_wait::fail_pidfd_open_on_this_thread(None);

            let (recorder, mut events) = spawned.expect("spawn without pidfd_open");
            assert!(
                recorder.waiter.is_none(),
                "errno {errno}: a waiter was registered"
            );
            let (capture, _killer, _controller) = recorder.start_capture_and_get_killer();
            let (seen, exited) = collect_until_exit(&mut events, Duration::from_secs(10));
            capture.join().expect("no panic").expect("capture succeeds");
            assert!(exited, "errno {errno}: no Exit event; saw {seen:?}");
            assert_eq!(data_of(&seen), "onetwo", "errno {errno}");
            assert!(
                matches!(seen.last(), Some(PtyEvent::Exit { code: Some(4), .. })),
                "errno {errno}: {seen:?}"
            );

            let (recorder, mut events) = idle.expect("spawn an idle child without pidfd_open");
            assert!(recorder.waiter.is_none());
            let (capture, mut killer, _controller) = recorder.start_capture_and_get_killer();
            thread::sleep(Duration::from_millis(300));
            let started = Instant::now();
            killer.kill().expect("terminate the idle child");
            let (seen, exited) = collect_until_exit(&mut events, Duration::from_secs(10));
            capture.join().expect("no panic").expect("capture succeeds");
            assert!(exited, "errno {errno}: no Exit after kill; saw {seen:?}");
            assert!(started.elapsed() < Duration::from_secs(3), "errno {errno}");
        }
    }

    /// A recorder's whole life (spawn, capture, exit, drop) leaves no
    /// descriptor behind in the recording process on Linux: not the master,
    /// the pidfd, nor the wake-up eventfd (PTYE-AREQ2). Many recorders run in
    /// one long-lived `ah` process, so a per-session leak accumulates. The
    /// count relies on nextest's process per test (the `just` recipes).
    #[cfg(target_os = "linux")]
    #[test]
    fn a_finished_recorder_leaves_no_descriptor_open() {
        let open_fds = || -> Vec<String> {
            let mut fds: Vec<String> = std::fs::read_dir("/proc/self/fd")
                .expect("/proc/self/fd")
                .filter_map(|entry| {
                    let entry = entry.ok()?;
                    let target = std::fs::read_link(entry.path()).ok()?;
                    Some(format!(
                        "{} -> {}",
                        entry.file_name().to_string_lossy(),
                        target.display()
                    ))
                })
                .collect();
            fds.sort();
            fds
        };
        // One recorder first, so lazily created process-wide descriptors
        // (none expected, but not this test's subject) exist before counting.
        let run = |script: &str| {
            let (recorder, mut events) = PtyRecorder::spawn(
                "sh",
                &["-c".to_string(), script.to_string()],
                PtyRecorderConfig::default(),
            )
            .expect("spawn the child");
            assert!(recorder.waiter.is_some(), "the event-driven path is in use");
            let (capture, killer, controller) = recorder.start_capture_and_get_killer();
            let (seen, exited) = collect_until_exit(&mut events, Duration::from_secs(10));
            capture.join().expect("no panic").expect("capture succeeds");
            assert!(exited, "no Exit; saw {seen:?}");
            drop((killer, controller, events));
        };
        run("printf warmup");
        let before = open_fds();
        for _ in 0..5 {
            // Exits seen at EOF, and exits the pidfd reports while a
            // descendant still holds the slave: the second is the path where
            // the waiter itself closes its pidfd.
            run("printf x; sleep 0.05; printf y");
            run("printf x; sleep 0.3 & exit 0");
        }
        // The input-delivery thread lets go of its descriptor as it ends.
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut after = open_fds();
        while after.len() > before.len() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
            after = open_fds();
        }
        assert!(
            after.len() <= before.len(),
            "descriptors leaked by 5 recorders:\nbefore: {before:#?}\nafter: {after:#?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn pty_child_killer_terminates_background_process_group_members() {
        let temp = tempfile::TempDir::new().expect("create PTY process-group fixture");
        let grandchild_pid_file = temp.path().join("grandchild.pid");
        let mut config = PtyRecorderConfig::default();
        config.env_vars.push((
            "AH_TEST_GRANDCHILD_PID_FILE".to_string(),
            grandchild_pid_file.to_string_lossy().into_owned(),
        ));
        let (recorder, _events) = PtyRecorder::spawn(
            "sh",
            &[
                "-c".to_string(),
                "sleep 300 & echo $! > \"$AH_TEST_GRANDCHILD_PID_FILE\"; wait".to_string(),
            ],
            config,
        )
        .expect("spawn PTY process-group fixture");
        let child_pid = recorder.child_pid().expect("PTY child PID");
        // The shell's `>` creates the file before `echo` writes to it, so the
        // file existing is not the PID being there: wait for the whole line.
        // (Reading as soon as the file appeared parsed an empty string once.)
        // The bound is a hang guard, not an expected duration.
        let deadline = Instant::now() + PROCESS_GROUP_FIXTURE_HANG_GUARD;
        let grandchild_pid: i32 = loop {
            if let Ok(contents) = std::fs::read_to_string(&grandchild_pid_file) {
                if contents.ends_with('\n') {
                    break contents.trim().parse().expect("parse PTY background process PID");
                }
            }
            assert!(
                Instant::now() < deadline,
                "PTY child did not report background process PID"
            );
            thread::sleep(Duration::from_millis(20));
        };

        let (capture, mut killer, _controller) = recorder.start_capture_and_get_killer();
        let signal_target = crate::validated_pty_signal_target(child_pid)
            .expect("resolve child-owned PTY signal target");
        assert_eq!(
            signal_target,
            crate::PtySignalTarget::ProcessGroup(child_pid as libc::pid_t),
            "portable PTY child must own the process group exercised by this regression"
        );
        killer.kill().expect("terminate PTY child process group");
        capture
            .join()
            .expect("PTY capture thread must not panic")
            .expect("PTY capture must finish after process-group termination");

        // Generous: a killed descendant is only gone once the reparenting
        // `init`/`launchd` reaps it, which a loaded host can delay.
        let deadline = Instant::now() + PROCESS_GROUP_FIXTURE_HANG_GUARD;
        let grandchild_exited = loop {
            // SAFETY: signal 0 only probes the dedicated fixture PID.
            let alive = unsafe { libc::kill(grandchild_pid, 0) == 0 };
            if !alive {
                break true;
            }
            if Instant::now() >= deadline {
                break false;
            }
            thread::sleep(Duration::from_millis(20));
        };
        if !grandchild_exited {
            // SAFETY: fail-safe cleanup for the PID created by this test.
            unsafe {
                libc::kill(grandchild_pid, libc::SIGKILL);
            }
        }

        let log = format!(
            "pty_child_pid={child_pid}\ngrandchild_pid={grandchild_pid}\n\
             signal_target={signal_target:?}\ngrandchild_exited={grandchild_exited}\n"
        );
        let log_path = write_test_log(
            "pty-child-killer-terminates-background-process-group-members",
            &log,
        );
        assert!(
            grandchild_exited,
            "PTY child killer left a background process alive; log={} ({} bytes)",
            log_path.display(),
            std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or_default()
        );
    }

    #[cfg(unix)]
    #[test]
    fn pty_child_killer_retains_group_after_leader_exit() {
        let temp = tempfile::TempDir::new().expect("create exited-leader PTY fixture");
        let grandchild_pid_file = temp.path().join("grandchild.pid");
        let mut config = PtyRecorderConfig::default();
        config.env_vars.push((
            "AH_TEST_GRANDCHILD_PID_FILE".to_string(),
            grandchild_pid_file.to_string_lossy().into_owned(),
        ));
        let (recorder, _events) = PtyRecorder::spawn(
            "sh",
            &[
                "-c".to_string(),
                "trap '' HUP; sleep 300 & echo $! > \"$AH_TEST_GRANDCHILD_PID_FILE\"; exit 0"
                    .to_string(),
            ],
            config,
        )
        .expect("spawn exited-leader PTY fixture");
        let child_pid = recorder.child_pid().expect("PTY child PID");
        let (capture, mut killer, _controller) = recorder.start_capture_and_get_killer();
        capture
            .join()
            .expect("PTY capture thread must not panic")
            .expect("PTY capture must finish after leader exit");

        let grandchild_pid: i32 = std::fs::read_to_string(&grandchild_pid_file)
            .expect("read PTY background process PID")
            .trim()
            .parse()
            .expect("parse PTY background process PID");
        // SAFETY: signal 0 only probes the dedicated fixture PID.
        let grandchild_survived_leader = unsafe { libc::kill(grandchild_pid, 0) == 0 };
        let leader_is_reaped = crate::validated_pty_signal_target(child_pid).is_err();

        let kill_result = killer.kill();
        // Generous: a killed descendant is only gone once the reparenting
        // `init`/`launchd` reaps it, which a loaded host can delay.
        let deadline = Instant::now() + PROCESS_GROUP_FIXTURE_HANG_GUARD;
        let grandchild_exited = loop {
            // SAFETY: signal 0 only probes the dedicated fixture PID.
            let alive = unsafe { libc::kill(grandchild_pid, 0) == 0 };
            if !alive {
                break true;
            }
            if Instant::now() >= deadline {
                break false;
            }
            thread::sleep(Duration::from_millis(20));
        };
        if !grandchild_exited {
            // SAFETY: fail-safe cleanup for the PID created by this test.
            unsafe {
                libc::kill(grandchild_pid, libc::SIGKILL);
            }
        }

        let log = format!(
            "pty_child_pid={child_pid}\ngrandchild_pid={grandchild_pid}\n\
             leader_is_reaped={leader_is_reaped}\n\
             grandchild_survived_leader={grandchild_survived_leader}\n\
             kill_result={kill_result:?}\ngrandchild_exited={grandchild_exited}\n"
        );
        let log_path = write_test_log("pty-child-killer-retains-exited-group", &log);
        assert!(
            leader_is_reaped,
            "fixture leader must exit before cleanup; log={} ({} bytes)",
            log_path.display(),
            std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or_default()
        );
        assert!(
            grandchild_survived_leader,
            "fixture descendant must survive the leader to exercise the race; log={} ({} bytes)",
            log_path.display(),
            std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or_default()
        );
        assert!(
            kill_result.is_ok(),
            "retained PTY target must remain signalable; log={} ({} bytes)",
            log_path.display(),
            std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or_default()
        );
        assert!(
            grandchild_exited,
            "retained PTY target left the descendant alive; log={} ({} bytes)",
            log_path.display(),
            std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or_default()
        );
    }

    /// Regression: the Windows piped backend spawned the recorded child through
    /// `std::process::Command`, which inherits the whole environment, so the
    /// executor daemon's `AH_VAULT_PASSPHRASE` reached the agent there.
    #[test]
    fn a_std_command_spawn_withholds_the_vault_unlock_secret() {
        let mut cmd = std::process::Command::new("agent");
        withhold_vault_secret_env(&mut cmd, &[]);
        let removed: Vec<_> = cmd
            .get_envs()
            .filter(|(_, value)| value.is_none())
            .map(|(key, _)| key.to_string_lossy().into_owned())
            .collect();
        for key in ambient_vault_secret_env_keys() {
            assert!(
                removed.iter().any(|k| k == key),
                "{key} not withheld: {removed:?}"
            );
        }

        let mut named = std::process::Command::new("agent");
        let explicit = vec![("AH_VAULT_PASSPHRASE".to_string(), "named".to_string())];
        withhold_vault_secret_env(&mut named, &explicit);
        assert!(
            !named.get_envs().any(|(key, _)| key == "AH_VAULT_PASSPHRASE"),
            "an explicitly named variable is left to the caller"
        );
    }

    #[test]
    fn the_vault_unlock_secret_is_never_inherited_but_can_be_passed_explicitly() {
        for key in ambient_vault_secret_env_keys() {
            assert!(!should_inherit_ambient_env_var(
                std::ffi::OsStr::new(key),
                &[],
                &[]
            ));
            let explicit = vec![((*key).to_string(), "named-by-the-caller".to_string())];
            assert!(should_inherit_ambient_env_var(
                std::ffi::OsStr::new(key),
                &explicit,
                &[]
            ));
        }
        assert!(should_inherit_ambient_env_var(
            std::ffi::OsStr::new("HOME"),
            &[],
            &[]
        ));
    }

    /// A key the spawn withholds (`env_remove`) is not inherited, unless the
    /// spawn also sets it explicitly; other keys are unaffected.
    #[test]
    fn a_withheld_variable_is_not_inherited_unless_set_explicitly() {
        let withheld = vec!["AH_SESSION_ID".to_string()];
        assert!(!should_inherit_ambient_env_var(
            std::ffi::OsStr::new("AH_SESSION_ID"),
            &[],
            &withheld
        ));
        assert!(should_inherit_ambient_env_var(
            std::ffi::OsStr::new("AH_SESSION_ID"),
            &[("AH_SESSION_ID".to_string(), "mine".to_string())],
            &withheld
        ));
        assert!(should_inherit_ambient_env_var(
            std::ffi::OsStr::new("HOME"),
            &[],
            &withheld
        ));
    }

    #[test]
    fn ambient_command_trace_env_is_not_inherited_without_explicit_request() {
        let explicit_env = Vec::new();
        let mut log = String::new();
        log.push_str("ambient command-trace env inheritance decisions\n");

        for key in ambient_command_trace_env_keys() {
            let should_inherit =
                should_inherit_ambient_env_var(std::ffi::OsStr::new(key), &explicit_env, &[]);
            log.push_str(&format!("{key}: {should_inherit}\n"));
            assert!(
                !should_inherit,
                "ambient {key} must not leak into recorded PTY children; log={}",
                write_test_log(
                    "ambient-command-trace-env-is-not-inherited-without-explicit-request",
                    &log
                )
                .display()
            );
        }

        assert!(
            should_inherit_ambient_env_var(std::ffi::OsStr::new("PATH"), &explicit_env, &[]),
            "ordinary parent env vars should continue to be inherited; log={}",
            write_test_log(
                "ambient-command-trace-env-is-not-inherited-without-explicit-request",
                &log
            )
            .display()
        );
        let _ = write_test_log(
            "ambient-command-trace-env-is-not-inherited-without-explicit-request",
            &log,
        );
    }

    #[test]
    fn explicit_command_trace_env_is_preserved_for_recorder_injection() {
        let explicit_env: Vec<(String, String)> = ambient_command_trace_env_keys()
            .iter()
            .map(|key| ((*key).to_string(), "explicit".to_string()))
            .collect();
        let mut log = String::new();
        log.push_str("explicit command-trace env inheritance decisions\n");

        for key in ambient_command_trace_env_keys() {
            let should_inherit =
                should_inherit_ambient_env_var(std::ffi::OsStr::new(key), &explicit_env, &[]);
            log.push_str(&format!("{key}: {should_inherit}\n"));
            assert!(
                should_inherit,
                "explicit {key} must remain available for intentional recorder injection; log={}",
                write_test_log(
                    "explicit-command-trace-env-is-preserved-for-recorder-injection",
                    &log
                )
                .display()
            );
        }
        let _ = write_test_log(
            "explicit-command-trace-env-is-preserved-for-recorder-injection",
            &log,
        );
    }

    /// Verifies TerminalState processes data and updates screen contents.
    #[test]
    fn test_terminal_state_basic() {
        let mut term = TerminalState::new(24, 80);

        let data = b"Hello, world!\n";
        term.process_data(data);

        // Check that parser processed the data
        let screen = term.parser().screen();
        assert!(screen.contents().contains("Hello"));
    }

    /// Verifies TerminalState accumulates content across multiple write operations.
    #[test]
    fn test_terminal_state_multiple_writes() {
        let mut term = TerminalState::new(24, 80);

        term.process_data(b"Line 1\n");
        term.process_data(b"Line 2\n");

        let screen = term.parser().screen();
        let contents = screen.contents();
        assert!(contents.contains("Line 1"));
        assert!(contents.contains("Line 2"));
    }

    /// Verifies RecordingSession writes an initial resize record to the recording file.
    #[tokio::test]
    async fn test_recording_session_initial_resize_record() -> Result<()> {
        use crate::writer::WriterConfig;
        use tempfile::NamedTempFile;

        let temp = NamedTempFile::new()?;
        let path = temp.path().to_path_buf();

        let config = WriterConfig::default();
        let writer = AhrWriter::create(&path, config)?;

        // Create a mock recorder handle and receiver for testing
        use std::thread;
        let recorder_handle = thread::spawn(|| Ok(()));

        // Create mock child killer
        #[derive(Debug)]
        struct MockChildKiller;
        impl portable_pty::ChildKiller for MockChildKiller {
            fn kill(&mut self) -> std::io::Result<()> {
                Ok(())
            }

            fn clone_killer(&self) -> Box<dyn portable_pty::ChildKiller + Send + Sync> {
                Box::new(MockChildKiller)
            }
        }
        let child_killer =
            Box::new(MockChildKiller) as Box<dyn portable_pty::ChildKiller + Send + Sync>;

        // Create mock receiver
        let (tx, rx) = mpsc::unbounded_channel::<PtyEvent>();
        drop(tx); // Close sender to simulate end of events

        // (removed unused pty_config construction)

        // Create recording terminal state with the expected dimensions
        let recording_terminal_state = Some(std::rc::Rc::new(std::cell::RefCell::new(
            TerminalState::new(40, 120),
        )));

        // Create recording session - this should write initial resize record
        let session = RecordingSession::new(
            None, // pty_writer - not needed for this test
            recorder_handle,
            child_killer,
            rx,
            Some(writer),
            recording_terminal_state,
        );

        // Wait for session to finish processing (though it should finish immediately since we dropped the sender)
        let mut session = session;
        while session.next_event().await.is_some() {}

        // Finalize the session to flush any remaining data
        session.finalize().await?;

        // Read back the AHR file and verify it starts with a resize record
        use crate::reader::AhrReader;
        let mut reader = AhrReader::new(&path)?;
        let events = reader.read_all_events()?;

        // First event should be a resize record with the correct dimensions
        assert!(
            !events.is_empty(),
            "AHR file should contain at least one event"
        );
        match &events[0] {
            crate::AhrEvent::Resize { cols, rows, .. } => {
                assert_eq!(*cols, 120, "Initial resize should have correct columns");
                assert_eq!(*rows, 40, "Initial resize should have correct rows");
            }
            other => panic!("First event should be a resize record, got {:?}", other),
        }

        Ok(())
    }

    /// Verifies producer snapshot metadata remains exact after fusion and AHR persistence.
    #[tokio::test]
    async fn test_tool_snapshot_preserves_producer_metadata_through_fusion() -> Result<()> {
        use crate::format::EVENT_TAG_TOOL_EXECUTION;
        use crate::reader::AhrReader;
        use crate::writer::WriterConfig;
        use tempfile::NamedTempFile;

        #[derive(Debug)]
        struct MockChildKiller;
        impl portable_pty::ChildKiller for MockChildKiller {
            fn kill(&mut self) -> std::io::Result<()> {
                Ok(())
            }

            fn clone_killer(&self) -> Box<dyn portable_pty::ChildKiller + Send + Sync> {
                Box::new(MockChildKiller)
            }
        }

        let temp = NamedTempFile::new()?;
        let path = temp.path().to_path_buf();
        let writer = AhrWriter::create(&path, WriterConfig::default())?;
        let recorder_handle = thread::spawn(|| Ok(()));
        let (_tx, rx) = mpsc::unbounded_channel::<PtyEvent>();
        let child_killer =
            Box::new(MockChildKiller) as Box<dyn portable_pty::ChildKiller + Send + Sync>;

        let mut session =
            RecordingSession::new(None, recorder_handle, child_killer, rx, Some(writer), None);
        session.enable_fusion_buffer(FusionConfig::default());
        // Registry metadata is deliberately different. The label and index
        // supplied with the snapshot are authoritative across fusion.
        session.register_expected_event("grok-write-strings", "derived-write", 7);
        session.feed_session_event(
            Some("grok-write-strings"),
            EVENT_TAG_TOOL_EXECUTION,
            br#"{"type":"tool_result","tool_call_id":"grok-write-strings"}"#.to_vec(),
            true,
        )?;
        session.process_snapshot_event_with_event_indices(
            42,
            Some("shim-tool-result-write:grok-write-strings"),
            now_ns(),
            Some("grok-write-strings"),
            Some(23),
            0,
        )?;
        session.finalize().await?;

        let mut reader = AhrReader::new(&path)?;
        let events = reader.read_all_events()?;
        let snapshot = events
            .iter()
            .find_map(|event| match event {
                crate::AhrEvent::Snapshot(snapshot) if snapshot.snapshot_id == Some(42) => {
                    Some(snapshot)
                }
                _ => None,
            })
            .expect("tool snapshot should be persisted");

        assert_eq!(snapshot.expected_event_index, Some(23));
        assert_eq!(snapshot.observed_event_index, Some(0));
        assert_eq!(
            snapshot.label.as_deref(),
            Some("shim-tool-result-write:grok-write-strings")
        );

        Ok(())
    }

    /// Concurrent spawns must each honor their OWN `PtyRecorderConfig.cwd`.
    ///
    /// Regression guard: the remote command-exec daemon used to satisfy a
    /// requested cwd by mutating the process-global `set_current_dir` around
    /// each spawn (a `CwdGuard`). Because `portable-pty` reads the process cwd
    /// at spawn time, overlapping spawns raced on that global — a child could
    /// launch in the wrong directory, or a concurrent guard's restore could
    /// reset the cwd mid-spawn and `spawn_command` failed outright with
    /// "failed to spawn child under PTY". This manifested as goose (which forks
    /// many concurrent helpers) flaking under load. With a per-config `cwd`
    /// each spawn is independent. Launch many at once in distinct dirs and
    /// assert every child ran in its assigned directory.
    #[cfg(unix)]
    #[tokio::test]
    async fn concurrent_spawns_honor_distinct_per_config_cwd() {
        use tempfile::TempDir;

        // Distinct temp dirs; canonicalize so `pwd -P` (physical path, symlinks
        // resolved — e.g. macOS /tmp -> /private/tmp) matches what we assert.
        let dirs: Vec<TempDir> = (0..8).map(|_| TempDir::new().unwrap()).collect();
        let expected: Vec<std::path::PathBuf> =
            dirs.iter().map(|d| d.path().canonicalize().unwrap()).collect();

        let mut handles = Vec::new();
        for want in expected {
            handles.push(tokio::task::spawn_blocking(move || {
                let config = PtyRecorderConfig {
                    cwd: Some(want.clone()),
                    ..Default::default()
                };
                let (recorder, mut rx) =
                    PtyRecorder::spawn("sh", &["-c".to_string(), "pwd -P".to_string()], config)
                        .expect("spawn under PTY must succeed even under concurrency");
                let capture = recorder.start_capture();
                // Drain output until the child exits and the PTY hits EOF.
                let mut out = Vec::new();
                while let Some(ev) = rx.blocking_recv() {
                    if let PtyEvent::Data(d) = ev {
                        out.extend_from_slice(&d);
                    }
                }
                let _ = capture.join();
                (want, String::from_utf8_lossy(&out).into_owned())
            }));
        }

        for h in handles {
            let (want, got) = h.await.unwrap();
            assert!(
                got.contains(want.to_str().unwrap()),
                "child must run in its per-config cwd {want:?}; got PTY output {got:?}"
            );
        }
    }

    /// Regression: the PTY child's `$PWD` must name its cwd, not the recorder's.
    ///
    /// `CommandBuilder` seeds its environment from the launching process, and
    /// `build_pty_command` then deliberately re-applies **every** ambient
    /// variable on top (to defeat portable-pty's registry-derived base env on
    /// Windows). `PWD` rode along in that sweep, so a recorder started in
    /// directory A but configured with `cwd = B` set the child's OS cwd to B and
    /// handed it `PWD = A`.
    ///
    /// That is not cosmetic: the recorded child is normally a Node/Bun agent CLI,
    /// and `opencode run` bootstraps an instance for `$PWD` as well as for
    /// `process.cwd()` and runs the turn in the former — the exact failure fixed
    /// in `bc9492dc3` one code path over. The `assert_ne!` on the ambient decoy
    /// is what proves the fixture is real: without the fix the child's `PWD` IS
    /// the decoy.
    #[tokio::test]
    async fn pty_child_pwd_tracks_the_configured_cwd_not_the_launcher() {
        use tempfile::TempDir;

        // nextest gives each test its own process, so this cannot race a sibling.
        let decoy = TempDir::new().unwrap();
        std::env::set_var("PWD", decoy.path());

        let target = TempDir::new().unwrap();
        let config = PtyRecorderConfig {
            cwd: Some(target.path().to_path_buf()),
            ..Default::default()
        };

        let built = PtyRecorder::build_pty_command("true", &[], &config);

        assert_eq!(
            built.get_cwd().map(std::path::PathBuf::from),
            Some(target.path().to_path_buf()),
            "the PTY child's OS cwd must be the configured cwd"
        );
        assert_eq!(
            built.get_env("PWD").map(std::path::PathBuf::from),
            Some(target.path().to_path_buf()),
            "the PTY child's $PWD must name the configured cwd, not the \
             recorder's own directory"
        );
        assert_ne!(
            built.get_env("PWD").map(std::path::PathBuf::from),
            Some(decoy.path().to_path_buf()),
            "the ambient PWD must not survive the environment re-inheritance \
             sweep — if it does, this test is asserting nothing"
        );
    }

    /// The telemetry vendors' credentials stop at the processes that export
    /// (OpenTelemetry export M8, specs/OpenTelemetry-Observability-Export.md
    /// § "Exporter Lifecycle"): the recorded agent gets none, neither the
    /// presets' defaults nor a variable the inherited table names, while a
    /// recorded `ah` or `llm-api-proxy`, which export and withhold them from the
    /// agent themselves, keep them. Read from the command the recorder spawns.
    #[test]
    fn a_recorded_agent_inherits_no_telemetry_vendor_credential() {
        // nextest gives each test its own process, so this cannot race a sibling.
        let table = r#"{"enabled":false,"preset":"custom","endpoint":"http://127.0.0.1:9","api_key_env":"OUR_TABLE_API_KEY"}"#;
        std::env::set_var(ah_otel::TELEMETRY_OTEL_ENV, table);
        let credentials = [
            "DD_API_KEY",
            "LANGFUSE_SECRET_KEY",
            "HONEYCOMB_API_KEY",
            "OUR_TABLE_API_KEY",
        ];
        for name in credentials {
            std::env::set_var(name, "telemetry-vendor-credential-value");
        }
        let config = PtyRecorderConfig::default();
        let agent = PtyRecorder::build_pty_command("claude", &[], &config);
        assert!(
            agent.get_env(ah_otel::TELEMETRY_OTEL_ENV).is_some(),
            "vacuity guard: the recorded command inherits the environment"
        );
        for name in credentials {
            assert_eq!(
                agent.get_env(name),
                None,
                "the recorded agent inherits {name}"
            );
        }
        for exporter in ["/opt/agent-harbor/bin/ah", "llm-api-proxy"] {
            let built = PtyRecorder::build_pty_command(exporter, &[], &config);
            for name in credentials {
                assert!(
                    built.get_env(name).is_some(),
                    "{exporter} lost {name}, which it exports with"
                );
            }
        }
    }

    /// An explicit caller-supplied `PWD` still wins.
    ///
    /// The alignment above is a correction for an *inherited* value, not a
    /// veto on a deliberate one: `config.env_vars` is applied last precisely so
    /// a caller that knows better (a sandbox launcher handing the child a
    /// mount-relative logical path) keeps control.
    #[tokio::test]
    async fn explicit_env_var_pwd_outranks_the_cwd_alignment() {
        use tempfile::TempDir;

        let target = TempDir::new().unwrap();
        let config = PtyRecorderConfig {
            cwd: Some(target.path().to_path_buf()),
            env_vars: vec![("PWD".to_string(), "/deliberate/logical/path".to_string())],
            ..Default::default()
        };

        let built = PtyRecorder::build_pty_command("true", &[], &config);

        assert_eq!(
            built.get_env("PWD").map(std::path::PathBuf::from),
            Some(std::path::PathBuf::from("/deliberate/logical/path")),
            "an explicit env_vars PWD must outrank the cwd-derived default"
        );
    }
}
