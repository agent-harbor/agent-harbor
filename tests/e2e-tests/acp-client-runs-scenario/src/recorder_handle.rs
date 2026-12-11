// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Handle for managing `ah agent record` subprocess in tests.
//!
//! This module provides infrastructure for using `ah agent record` as a PTY wrapper
//! in E2E tests. The recorder provides byte-perfect PTY capture with vt100 parsing,
//! IPC socket for snapshot notifications, and `.ahr` file output for replay/debugging.
//!
//! # Architecture
//!
//! ```text
//! Test Harness
//!     │
//!     └─► RecorderHandle (ah agent record)
//!         ├─► PTY master (wrapped agent)
//!         ├─► session socket (input injection via TaskManagerMessage)
//!         ├─► .ahr output file (recording)
//!         └─► Task manager socket (event streaming)
//! ```
//!
//! # Usage
//!
//! ```rust,ignore
//! use acp_client_runs_scenario::recorder_handle::{RecorderHandle, RecorderOptions};
//! use std::path::PathBuf;
//!
//! let options = RecorderOptions {
//!     out_file: Some(PathBuf::from("/tmp/test.ahr")),
//!     task_manager_socket: Some(PathBuf::from("/tmp/events.sock")),
//!     headless: true,
//!     ..Default::default()
//! };
//!
//! let mut recorder = RecorderHandle::spawn(
//!     "opencode-local acp",
//!     &PathBuf::from("/tmp/workspace"),
//!     options,
//! ).await?;
//!
//! // Inject input to the agent via the session socket
//! recorder.inject_input("Create a hello world file\n").await?;
//!
//! // Cleanup
//! recorder.kill().await?;
//! ```
//!
//! # Session-socket protocol
//!
//! Input injection speaks the CURRENT `ah agent record` wire protocol: the
//! recorder binds a **session socket** (`--session-socket <path>`,
//! `setup_session_socket` in `crates/ah-tui/src/record.rs`) and reads
//! length-prefixed SSZ [`TaskManagerMessage`] frames from any follower that
//! connects. To inject keystrokes the handle connects to that socket and writes
//! a [`TaskManagerMessage::InjectInput`] frame (4-byte little-endian length
//! prefix + SSZ payload); the recorder forwards the bytes to the wrapped agent's
//! PTY. The obsolete `--ipc-socket` + JSON inject protocol no longer exists on
//! the `ah agent record` CLI and has been removed here.

use ah_core::task_manager_wire::TaskManagerMessage;
use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
#[cfg(unix)]
use sysinfo::{Pid as SysPid, ProcessStatus, System};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, Command};
use tokio::time::timeout;
use tracing::{debug, info, warn};

/// `true` when `name` is a POSIX shell environment-variable name, i.e. the
/// left-hand side of a leading `NAME=value` assignment in a recorder command.
fn is_shell_environment_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|first| first == '_' || first.is_ascii_alphabetic())
        && chars.all(|character| character == '_' || character.is_ascii_alphanumeric())
}

/// A recorder command split into its leading `NAME=value` assignments and the
/// argv that follows: `(environment, argv)`.
pub type SplitRecorderCommand = (Vec<(String, String)>, Vec<String>);

/// Split a POSIX recorder command string into the leading `NAME=value`
/// assignments and the argv that follows them.
///
/// THE single parse of a recorder command string: the assignments are what
/// [`RecorderOptions::env_vars`] forwards to `ah agent record --env`, and the
/// argv is what the recorder must ultimately spawn. Deriving both from one
/// tokenization keeps the two halves from ever disagreeing about where the
/// environment prefix stops and the executable begins.
pub fn split_recorder_command(command: &str) -> Result<SplitRecorderCommand> {
    let tokens = shell_words::split(command).context("parse recorder agent command")?;
    let mut environment = Vec::new();
    let mut argv = Vec::new();
    let mut in_prefix = true;
    for token in tokens {
        if in_prefix {
            match token.split_once('=') {
                Some((name, value)) if is_shell_environment_name(name) => {
                    environment.push((name.to_string(), value.to_string()));
                    continue;
                }
                _ => in_prefix = false,
            }
        }
        argv.push(token);
    }
    Ok((environment, argv))
}

/// Append the recorded child command to `cmd`, after the `--` separator.
///
/// On Unix the command string is handed to `sh -c` verbatim, exactly as it
/// always has been: `sh` applies the leading `NAME=value` assignments and
/// resolves the executable from the child's `PATH`.
///
/// On Windows the shell is bypassed. MSYS/git-bash `sh` resolves a bare command
/// name by exact filename and does NOT honour Windows `PATHEXT`, so an agent
/// installed only as `<name>.cmd` — how the DIY toolchain installs gemini and
/// qwen, with no extension-less sibling — dies with
/// `sh: line 1: <name>: command not found` (exit 127) before the recorder ever
/// creates its session socket. `ah agent record` resolves the program itself
/// (PATHEXT-aware, and node-wrapping a launcher shim), so we hand it a plain
/// argv instead. Dropping the assignments loses nothing: they are forwarded
/// structurally through `--env` from the same [`split_recorder_command`] parse,
/// which is the production contract the recorder applies to its PTY child.
fn push_recorded_child_command(cmd: &mut Command, agent_cmd: &str) -> Result<()> {
    cmd.arg("--");
    if cfg!(windows) {
        let (_, argv) = split_recorder_command(agent_cmd)?;
        let (program, args) = argv
            .split_first()
            .with_context(|| format!("recorder agent command has no executable: {agent_cmd}"))?;
        cmd.arg(program);
        cmd.args(args);
    } else {
        // Unix is untouched: not even the tokenization runs, so a command string
        // the recorder used to accept cannot start failing to parse here.
        cmd.arg("sh").arg("-c").arg(agent_cmd);
    }
    Ok(())
}

fn recorder_output_log_paths() -> Result<(PathBuf, PathBuf)> {
    let directory =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-logs/recorder-output");
    std::fs::create_dir_all(&directory).with_context(|| {
        format!(
            "create recorder output log directory {}",
            directory.display()
        )
    })?;
    let id = uuid::Uuid::new_v4();
    let stderr_path = directory.join(format!("ah-agent-record-{id}.stderr.log"));
    let stdout_path = directory.join(format!("ah-agent-record-{id}.stdout.log"));
    std::fs::write(&stderr_path, b"stream=stderr\n")
        .with_context(|| format!("initialize recorder stderr log {}", stderr_path.display()))?;
    std::fs::write(&stdout_path, b"stream=stdout\n")
        .with_context(|| format!("initialize recorder stdout log {}", stdout_path.display()))?;
    Ok((stderr_path, stdout_path))
}

fn output_log_hint(path: &Path) -> String {
    let size = std::fs::metadata(path).map(|metadata| metadata.len()).unwrap_or(0);
    format!("log={} ({size} bytes)", path.display())
}

fn spawn_output_capture<R>(
    mut reader: R,
    path: PathBuf,
    stream_name: &'static str,
) -> tokio::task::JoinHandle<()>
where
    R: AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let mut log = match tokio::fs::OpenOptions::new().append(true).open(&path).await {
            Ok(log) => log,
            Err(error) => {
                warn!(%error, stream_name, path = %path.display(), "Failed to open recorder output log");
                return;
            }
        };
        let mut buffer = [0_u8; 8192];
        loop {
            match reader.read(&mut buffer).await {
                Ok(0) => break,
                Ok(bytes_read) => {
                    if let Err(error) = log.write_all(&buffer[..bytes_read]).await {
                        warn!(%error, stream_name, path = %path.display(), "Failed to persist recorder output");
                        break;
                    }
                }
                Err(error) => {
                    let diagnostic =
                        format!("\n[capture-error stream={stream_name} error={error}]\n");
                    let _ = log.write_all(diagnostic.as_bytes()).await;
                    warn!(%error, stream_name, path = %path.display(), "Failed to read recorder output");
                    break;
                }
            }
        }
        let _ = log.flush().await;
    })
}

async fn join_output_capture(
    mut task: tokio::task::JoinHandle<()>,
    path: &Path,
    stream_name: &str,
) -> Result<()> {
    match timeout(Duration::from_secs(1), &mut task).await {
        Ok(result) => result.with_context(|| {
            format!(
                "join recorder {stream_name} capture; {}",
                output_log_hint(path)
            )
        }),
        Err(_) => {
            task.abort();
            let _ = task.await;
            bail!(
                "recorder {stream_name} capture did not stop after EOF; {}",
                output_log_hint(path)
            )
        }
    }
}

/// A PID plus its kernel start time. Tracking both prevents teardown from
/// signalling an unrelated process if a descendant exits and its PID is reused.
#[cfg(unix)]
#[derive(Clone, Debug)]
struct ProcessIdentity {
    pid: u32,
    start_time: u64,
    depth: usize,
    #[cfg(target_os = "linux")]
    pidfd: Result<
        std::sync::Arc<ah_proc_contain::linux::pidfd::PidFd>,
        ah_proc_contain::linux::pidfd::PidFdError,
    >,
}

#[cfg(unix)]
fn process_identity(pid: u32, start_time: u64, depth: usize) -> ProcessIdentity {
    ProcessIdentity {
        pid,
        start_time,
        depth,
        #[cfg(target_os = "linux")]
        pidfd: ah_proc_contain::linux::pidfd::PidFd::open(pid).map(std::sync::Arc::new),
    }
}

#[cfg(unix)]
fn snapshot_process_tree(root_pid: u32) -> Vec<ProcessIdentity> {
    use std::collections::HashMap;

    let system = System::new_all();
    let root = SysPid::from_u32(root_pid);
    let Some(root_process) = system.process(root) else {
        return Vec::new();
    };
    let mut depths = HashMap::from([(root, 0usize)]);
    loop {
        let mut added = false;
        for (pid, process) in system.processes() {
            if depths.contains_key(pid) {
                continue;
            }
            let Some(parent_depth) = process.parent().and_then(|parent| depths.get(&parent)) else {
                continue;
            };
            depths.insert(*pid, parent_depth + 1);
            added = true;
        }
        if !added {
            break;
        }
    }
    let mut identities = depths
        .into_iter()
        .filter_map(|(pid, depth)| {
            system
                .process(pid)
                .map(|process| process_identity(pid.as_u32(), process.start_time(), depth))
        })
        .collect::<Vec<_>>();
    identities.sort_by_key(|identity| std::cmp::Reverse(identity.depth));
    if !identities.iter().any(|identity| identity.pid == root_pid) {
        identities.push(process_identity(root_pid, root_process.start_time(), 0));
    }
    identities
}

#[cfg(unix)]
fn surviving_processes(identities: &[ProcessIdentity]) -> Vec<ProcessIdentity> {
    let system = System::new_all();
    identities
        .iter()
        .filter(|identity| {
            system.process(SysPid::from_u32(identity.pid)).is_some_and(|process| {
                process.start_time() == identity.start_time
                    && process.status() != ProcessStatus::Zombie
            })
        })
        .cloned()
        .collect()
}

#[cfg(unix)]
std::thread_local! {
    #[cfg(test)]
    static PROCESS_SYSTEM_SNAPSHOT_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(unix)]
fn process_system_snapshot() -> System {
    #[cfg(test)]
    PROCESS_SYSTEM_SNAPSHOT_COUNT.with(|count| count.set(count.get() + 1));
    System::new_all()
}

#[cfg(unix)]
fn process_identity_is_current(system: &System, identity: &ProcessIdentity) -> bool {
    let caller_pid = std::process::id();
    if identity.pid <= 1 || identity.pid == caller_pid {
        return false;
    }
    system.process(SysPid::from_u32(identity.pid)).is_some_and(|process| {
        process.start_time() == identity.start_time && process.status() != ProcessStatus::Zombie
    })
}

#[cfg(unix)]
fn signal_process_identity_with_system(
    system: &System,
    identity: &ProcessIdentity,
    signal: libc::c_int,
) -> bool {
    if !process_identity_is_current(system, identity) {
        return false;
    }

    #[cfg(target_os = "linux")]
    match &identity.pidfd {
        Ok(pidfd) => return pidfd.send_signal(signal).is_ok(),
        Err(ah_proc_contain::linux::pidfd::PidFdError::NotSupported) => {}
        Err(_) => return false,
    }

    let Ok(pid) = libc::pid_t::try_from(identity.pid) else {
        return false;
    };
    // Non-Linux Unix has no portable stable process descriptor. Identity was
    // refreshed immediately above and only the positive PID is addressed.
    unsafe { libc::kill(pid, signal) == 0 }
}

#[cfg(all(unix, test))]
fn signal_process_identity(identity: &ProcessIdentity, signal: libc::c_int) -> bool {
    let system = process_system_snapshot();
    signal_process_identity_with_system(&system, identity, signal)
}

#[cfg(unix)]
fn signal_processes(identities: &[ProcessIdentity], signal: libc::c_int) {
    // sysinfo refreshes every process and substantial metadata. A recorder can
    // own hundreds of descendants, so validate the whole batch against one
    // coherent snapshot instead of repeating that host-wide scan per PID.
    let system = process_system_snapshot();
    for identity in identities {
        if !signal_process_identity_with_system(&system, identity, signal) {
            debug!(
                pid = identity.pid,
                signal, "Tracked process was not signalled"
            );
        }
    }
}

#[cfg(unix)]
async fn wait_for_processes_to_exit(
    identities: &[ProcessIdentity],
    wait_for: Duration,
) -> Vec<ProcessIdentity> {
    let deadline = tokio::time::Instant::now() + wait_for;
    let mut poll = tokio::time::interval(Duration::from_millis(10));
    loop {
        let survivors = surviving_processes(identities);
        if survivors.is_empty() || tokio::time::Instant::now() >= deadline {
            return survivors;
        }
        poll.tick().await;
    }
}

/// Configuration options for the recorder.
#[derive(Debug, Clone, Default)]
pub struct RecorderOptions {
    /// Path to write the .ahr recording file.
    ///
    /// If not set, no recording file is created.
    pub out_file: Option<PathBuf>,

    /// Path to the task manager socket for event streaming.
    ///
    /// When set, events are streamed to this socket in addition to
    /// being recorded in the .ahr file.
    pub task_manager_socket: Option<PathBuf>,

    /// Run in headless mode (no live viewer UI).
    ///
    /// Should be true for automated tests.
    pub headless: bool,

    /// Custom session socket path (passed to `ah agent record --session-socket`).
    ///
    /// If not set, a temporary socket path is created automatically. The
    /// recorder binds this socket and reads length-prefixed SSZ
    /// [`TaskManagerMessage`] frames from it for input injection.
    pub session_socket: Option<PathBuf>,

    /// Environment variables to pass to the agent.
    pub env_vars: Vec<(String, String)>,

    /// Terminal size (columns).
    pub cols: Option<u16>,

    /// Terminal size (rows).
    pub rows: Option<u16>,

    /// Agent-software identifier passed to `ah agent record --agent-software`.
    ///
    /// Selects the native-TUI question recognizer the recorder's question pipe
    /// (Agent-Question-Automation M12) uses for this recording. `None` leaves the
    /// pipe inert.
    pub agent_software: Option<String>,

    /// Enable the recorder's unattended native-TUI question pipe
    /// (`--native-tui-auto-answer`): the Manager answers a rendered question by
    /// injecting the selection keystrokes into the PTY.
    pub native_tui_auto_answer: bool,

    /// Pass `--no-monitoring` to the recorder, which disables request/command
    /// monitoring — most importantly the LD_PRELOAD command-trace shim
    /// (`libah_command_trace_shim`) that is otherwise injected into every agent
    /// child process. For Bun/Ink agents (amp) the shim both floods the PTY with
    /// its own INFO logging (corrupting the render the question recognizer reads)
    /// AND hooks every syscall of the runtime, ballooning the RivetKit bootstrap
    /// far past the composer-ready settle so the injected prompt is dropped. The
    /// native-TUI question pipe (`--agent-software` + `--native-tui-auto-answer`)
    /// is INDEPENDENT of monitoring, so it stays fully functional.
    pub no_monitoring: bool,

    /// The session id passed to `ah agent record --session-id`: the session
    /// the recording belongs to (the recorder hosts TUI injection only for a
    /// session of its own, Agent Notification Channel M6).
    pub session_id: Option<String>,

    /// Variables removed from the recorder's environment (and so from the
    /// recorded child's), for a test that must not inherit the session
    /// variables of the process running it.
    pub env_remove: Vec<String>,

    /// The LLM proxy's notification socket (`ah agent record
    /// --notification-socket`): the recorder connects to it and keeps the
    /// session's LLM traffic in the `.ahr` (the proxy runs with
    /// `--record-llm-traffic-in-ahr`; specs/LLM-Request-Capture.md).
    pub notification_socket: Option<PathBuf>,
}

/// Response from a snapshot request.
#[derive(Debug, Clone)]
pub struct SnapshotResponse {
    /// Byte offset in the PTY stream at snapshot time.
    pub byte_offset: u64,

    /// Terminal line number at snapshot time.
    pub line_number: u32,

    /// Current terminal screen content (if captured).
    pub screen_content: Option<String>,

    /// Timestamp of the snapshot.
    pub timestamp: chrono::DateTime<chrono::Utc>,
}

impl Default for SnapshotResponse {
    fn default() -> Self {
        Self {
            byte_offset: 0,
            line_number: 0,
            screen_content: None,
            timestamp: chrono::Utc::now(),
        }
    }
}

/// Handle for a running `ah agent record` process.
///
/// The process is automatically killed when this handle is dropped.
pub struct RecorderHandle {
    /// The recorder process.
    process: Child,

    /// Session socket path for input injection (`--session-socket`).
    session_socket: PathBuf,

    /// Whether we own the session socket (should clean up on drop).
    owns_session_socket: bool,

    /// Task manager socket for event streaming (if configured).
    task_manager_socket: Option<PathBuf>,

    /// Path to .ahr output file (if recording).
    ahr_file: Option<PathBuf>,

    /// Unique, persistent stderr artifact for this recorder process.
    stderr_log_path: PathBuf,

    /// Unique, persistent stdout artifact for this recorder process.
    stdout_log_path: PathBuf,

    /// Process stdin for direct input (fallback if IPC not available).
    stdin: Option<tokio::process::ChildStdin>,

    /// Process stderr reader for log capture.
    stderr_task: Option<tokio::task::JoinHandle<()>>,

    /// Process stdout reader for log capture. Draining stdout also prevents a
    /// headless recorder from blocking on a full pipe during teardown.
    stdout_task: Option<tokio::task::JoinHandle<()>>,

    /// The steps [`Self::kill`] took itself because the recorder did not
    /// retire its recorded tree through its own control path (see
    /// [`TeardownFallback`]). Empty when the recorder did all of it.
    teardown_fallbacks: Vec<TeardownFallback>,
}

/// A step [`RecorderHandle::kill`] takes on its own, outside the recorder's
/// control path, so that a broken recorder cannot leak processes into the
/// test runner. Each one means the product did not retire the recorded tree
/// by itself: a test of the recorder's teardown asserts that none was taken
/// ([`RecorderHandle::teardown_fallbacks`]), since the fallback would
/// otherwise hide exactly the regression it tests for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TeardownFallback {
    /// The control socket was unusable and descendants remained, so the
    /// harness sent them `SIGTERM` directly.
    SignalledDescendantsAfterDeadSocket,
    /// The forced stop could not be requested through the control socket, so
    /// the harness sent the tracked tree `SIGKILL` directly.
    KilledTreeAfterFailedForceRequest,
    /// The recorder did not exit after the forced stop, so the harness
    /// killed the recorder process itself.
    KilledUnresponsiveRecorder,
    /// Tracked descendants outlived the recorder's exit, so the harness sent
    /// them `SIGKILL` directly.
    KilledSurvivorsAfterRecorderExit,
}

// Manual Debug implementation because Child, ChildStdin, and JoinHandle don't implement Debug
impl std::fmt::Debug for RecorderHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecorderHandle")
            .field("session_socket", &self.session_socket)
            .field("owns_session_socket", &self.owns_session_socket)
            .field("task_manager_socket", &self.task_manager_socket)
            .field("ahr_file", &self.ahr_file)
            .field("stderr_log_path", &self.stderr_log_path)
            .field("stdout_log_path", &self.stdout_log_path)
            .field("pid", &self.process.id())
            .finish()
    }
}

impl RecorderHandle {
    /// Spawn a new `ah agent record` process.
    ///
    /// # Arguments
    ///
    /// * `agent_cmd` - Command to launch the agent (passed after --)
    /// * `working_dir` - Working directory for the agent
    /// * `options` - Configuration options for the recorder
    ///
    /// # Returns
    ///
    /// A handle to the running recorder process.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - The `ah` binary is not found
    /// - The process fails to spawn
    /// - The IPC socket cannot be created or connected
    pub async fn spawn(
        agent_cmd: &str,
        working_dir: &Path,
        options: RecorderOptions,
    ) -> Result<Self> {
        info!("Spawning ah agent record for command: {}", agent_cmd);

        let (stderr_log_path, stdout_log_path) = recorder_output_log_paths()?;

        // Determine session socket path (passed as `--session-socket`).
        let (session_socket, owns_session_socket) = if let Some(ref path) = options.session_socket {
            (path.clone(), false)
        } else {
            // Create a temporary socket path
            let socket_path = std::env::temp_dir().join(format!(
                "ah-record-{}.sock",
                uuid::Uuid::new_v4().as_simple()
            ));
            (socket_path, true)
        };

        // Resolve `ah` to the workspace target binary, not the system PATH copy.
        // On Nix-managed dev workstations the system PATH may carry a stale `ah`
        // that lacks current subcommands.
        let ah_bin = crate::workspace_binaries::resolve_or_build_binary("ah")
            .context("resolve workspace ah binary for recorder")?;

        // Build command
        let mut cmd = Command::new(&ah_bin);
        cmd.arg("agent").arg("record");

        // Add options
        if let Some(ref out) = options.out_file {
            cmd.arg("--out-file").arg(out);
        }

        if let Some(ref socket) = options.task_manager_socket {
            cmd.arg("--task-manager-socket").arg(socket);
        }

        // Current `ah agent record` CLI: `--session-socket` binds the socket that
        // followers (and this handle) connect to for length-prefixed SSZ
        // `TaskManagerMessage` frames (input injection / resize). The old
        // `--ipc-socket` + JSON protocol no longer exists.
        cmd.arg("--session-socket").arg(&session_socket);

        if options.headless {
            cmd.arg("--headless");
        }

        if let Some(cols) = options.cols {
            cmd.arg("--cols").arg(cols.to_string());
        }

        if let Some(rows) = options.rows {
            cmd.arg("--rows").arg(rows.to_string());
        }

        // Native-TUI question pipe (Agent-Question-Automation M12): thread the
        // agent identity so the recorder selects the right recognizer, and enable
        // unattended auto-answer when requested.
        if let Some(ref agent_software) = options.agent_software {
            cmd.arg("--agent-software").arg(agent_software);
        }
        if options.native_tui_auto_answer {
            cmd.arg("--native-tui-auto-answer");
        }
        if options.no_monitoring {
            cmd.arg("--no-monitoring");
        }
        if let Some(ref session_id) = options.session_id {
            cmd.arg("--session-id").arg(session_id);
        }
        if let Some(ref socket) = options.notification_socket {
            cmd.arg("--notification-socket").arg(socket);
        }
        for name in &options.env_remove {
            cmd.env_remove(name);
        }

        // Add environment variables
        for (key, value) in &options.env_vars {
            // `cmd.env` gives the recorder process the same effective values;
            // `--env` is the production contract that applies them to the PTY
            // child and lets recorder-owned session monitoring resolve the
            // child's isolated HOME/config roots without consulting host state.
            cmd.env(key, value);
            cmd.arg("--env").arg(format!("{key}={value}"));
        }

        // Add the agent command after --
        push_recorded_child_command(&mut cmd, agent_cmd)?;

        // The recorder's OS cwd AND its `$PWD`.
        //
        // `ah agent record` opens a PTY and launches the agent inside it, and the
        // PTY child inherits this process's environment (see
        // `ah_recorder::pty::PtyRecorder` re-applying `std::env::vars_os()`). So a
        // `current_dir` without a matching `PWD` does not merely mislocate the
        // recorder — it hands the *agent* the test runner's own directory, which
        // is the agent-harbor checkout. That is the same divergence that made
        // real `opencode` open its session against the monorepo instead of the
        // isolated workspace (`bc9492dc3`); it reaches the recorder-mode cells
        // through this one line. See `ah_core::child_working_dir`.
        ah_core::child_working_dir::set_tokio_child_working_dir(&mut cmd, working_dir);

        // Configure stdio. The recorder's stdin is `/dev/null`, never a pipe:
        // a recorded launch hands a piped stdin to the agent it records
        // (`specs/CLI/direct-launchers.md`: "the agent gets the pipe itself,
        // output through the PTY"), and a TUI agent such as Codex then refuses
        // to start ("stdin is not a terminal"). With `/dev/null` the recorder
        // keeps the PTY as the agent's stdin. Input reaches the agent through
        // the session socket ([`Self::inject_input`]), so the harness never
        // writes to the recorder's stdin.
        cmd.stdin(Stdio::null());
        cmd.stdout(Stdio::piped());
        cmd.stderr(Stdio::piped());
        cmd.kill_on_drop(true);

        debug!(
            "Spawning recorder with session socket: {}",
            session_socket.display()
        );

        let mut process = cmd.spawn().with_context(|| {
            format!(
                "Failed to spawn ah agent record; {}; {}",
                output_log_hint(&stderr_log_path),
                output_log_hint(&stdout_log_path)
            )
        })?;
        let pid = process.id();

        info!(
            pid = pid,
            session_socket = %session_socket.display(),
            "ah agent record process spawned"
        );

        // Capture stdin
        let stdin = process.stdin.take();

        // Drain both pipes continuously. Besides retaining exact diagnostics,
        // this prevents a verbose recorder from blocking when a pipe fills.
        let stderr_task = process
            .stderr
            .take()
            .map(|stderr| spawn_output_capture(stderr, stderr_log_path.clone(), "stderr"));
        let stdout_task = process
            .stdout
            .take()
            .map(|stdout| spawn_output_capture(stdout, stdout_log_path.clone(), "stdout"));

        // Wait for the session socket to be ready
        if let Err(error) =
            Self::wait_for_session_socket(&session_socket, Duration::from_secs(10)).await
        {
            let _ = process.start_kill();
            let _ = process.wait().await;
            if let Some(task) = stderr_task {
                let _ = join_output_capture(task, &stderr_log_path, "stderr").await;
            }
            if let Some(task) = stdout_task {
                let _ = join_output_capture(task, &stdout_log_path, "stdout").await;
            }
            return Err(error).with_context(|| {
                format!(
                    "recorder failed before its control socket became ready; {}; {}",
                    output_log_hint(&stderr_log_path),
                    output_log_hint(&stdout_log_path)
                )
            });
        }

        Ok(Self {
            process,
            session_socket,
            owns_session_socket,
            task_manager_socket: options.task_manager_socket,
            ahr_file: options.out_file,
            stderr_log_path,
            stdout_log_path,
            stdin,
            stderr_task,
            stdout_task,
            teardown_fallbacks: Vec::new(),
        })
    }

    /// Wait for the session socket to become available.
    ///
    /// Uses a try-connect loop instead of checking filesystem presence, since
    /// Windows named pipes have no filesystem entry to check.
    async fn wait_for_session_socket(socket_path: &Path, timeout_duration: Duration) -> Result<()> {
        let start = tokio::time::Instant::now();

        loop {
            match ah_ipc::connect(socket_path).await {
                Ok(_) => {
                    debug!("Session socket ready: {}", socket_path.display());
                    return Ok(());
                }
                Err(e) => {
                    debug!("Session socket not ready: {}", e);
                }
            }

            if start.elapsed() > timeout_duration {
                bail!(
                    "Timeout waiting for session socket: {}",
                    socket_path.display()
                );
            }

            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Get the session socket path (`--session-socket`).
    pub fn session_socket(&self) -> &Path {
        &self.session_socket
    }

    /// Get the task manager socket path (if configured).
    pub fn task_manager_socket(&self) -> Option<&Path> {
        self.task_manager_socket.as_deref()
    }

    /// Get the .ahr output file path (if recording).
    pub fn ahr_file(&self) -> Option<&Path> {
        self.ahr_file.as_deref()
    }

    /// Failure diagnostic for the recorder's complete stderr stream.
    pub fn stderr_log_hint(&self) -> String {
        output_log_hint(&self.stderr_log_path)
    }

    /// Failure diagnostic for both recorder output streams.
    pub fn output_log_hint(&self) -> String {
        format!(
            "stderr {}; stdout {}",
            output_log_hint(&self.stderr_log_path),
            output_log_hint(&self.stdout_log_path)
        )
    }

    /// Get the process ID.
    pub fn pid(&self) -> Option<u32> {
        self.process.id()
    }

    /// Inject input to the agent via the session socket.
    ///
    /// This sends input bytes to the agent's PTY, simulating keyboard input,
    /// using the CURRENT `ah agent record` wire protocol: a length-prefixed SSZ
    /// [`TaskManagerMessage::InjectInput`] frame written to the recorder's
    /// `--session-socket`. The recorder's `setup_session_socket` reader decodes
    /// the frame and forwards the raw bytes to the wrapped agent's PTY.
    ///
    /// The bytes are injected verbatim (no implicit newline): callers append a
    /// trailing `\n` themselves when they want to simulate the Enter key.
    ///
    /// # Arguments
    ///
    /// * `input` - The input string to inject (can include newlines, control chars)
    ///
    /// # Returns
    ///
    /// * `Ok(())` if the input was sent successfully
    /// * `Err` if the session socket connection fails
    pub async fn inject_input(&mut self, input: &str) -> Result<()> {
        debug!("Injecting input via session socket: {:?}", input);

        // The recorder reads these frames from the session socket (record.rs
        // `setup_session_socket`) and forwards InjectInput bytes to the PTY.
        self.send_session_command(
            TaskManagerMessage::InjectInput(input.as_bytes().to_vec()),
            "InjectInput",
        )
        .await
    }

    /// Deliver a human answer (Agent-Question-Automation M14 human path) to the
    /// currently PARKED native-TUI question, via a length-prefixed SSZ
    /// [`TaskManagerMessage::DeliverQuestionAnswer`] frame. Unlike [`inject_input`]
    /// (raw PTY bytes), the recorder routes this to the native-TUI question pipe's
    /// `deliver_answer` (recognize → drive → confirm), so the answer is the option
    /// LABEL (e.g. `"JWT"`), not keystrokes, and a `SessionResumed { Human }` is
    /// emitted when it lands.
    ///
    /// [`inject_input`]: RecorderHandle::inject_input
    pub async fn deliver_question_answer(&mut self, answer: &str) -> Result<()> {
        debug!(
            "Delivering human question answer via session socket: {:?}",
            answer
        );
        self.send_session_command(
            TaskManagerMessage::DeliverQuestionAnswer(answer.as_bytes().to_vec()),
            "DeliverQuestionAnswer",
        )
        .await
    }

    /// Send one command frame over the recorder's session socket and keep the
    /// connection until the recorder acknowledges it
    /// ([`ah_core::session_control::send_acknowledged`]). A client that closed
    /// right after its write could be refused on macOS, where the recorder
    /// attests a peer by a pid the kernel stops reporting once the peer has
    /// closed, and its frame was then dropped without a trace (`specs/Auto-Daemonization.md`, the session socket's steering rule;
    /// `test_recorder_obeys_a_socket_stop_sent_while_it_cannot_accept` in
    /// `tests/recorder_integration.rs`).
    ///
    /// A refused or unapplied frame is an error; an unconfirmed one (a recorder
    /// binary that predates acknowledgements, or no answer in time) is logged
    /// and accepted, as every frame was before acknowledgements.
    pub async fn send_session_command(&self, frame: TaskManagerMessage, what: &str) -> Result<()> {
        let mut socket = ah_ipc::connect(&self.session_socket).await.with_context(|| {
            format!(
                "connect to recorder session socket {} for {what}; {}",
                self.session_socket.display(),
                self.output_log_hint()
            )
        })?;
        let outcome = ah_core::session_control::send_acknowledged(
            &mut socket,
            std::slice::from_ref(&frame),
            ah_core::session_control::SESSION_CONTROL_ACK_TIMEOUT,
        )
        .await
        .with_context(|| format!("send {what} frame; {}", self.output_log_hint()))?
        .into_result()
        .with_context(|| format!("{what} frame dropped; {}", self.output_log_hint()))?;
        if let ah_core::session_control::SessionControlOutcome::Unconfirmed(reason) = outcome {
            warn!(%reason, what, "recorder did not confirm a session-socket command");
        }
        Ok(())
    }

    async fn signal_recorded_process_tree(&self, signal: u32) -> Result<()> {
        self.send_session_command(
            TaskManagerMessage::Signal(signal),
            &format!("Signal({signal})"),
        )
        .await
    }

    /// [`Self::signal_recorded_process_tree`] without an async runtime, for
    /// `Drop`. Bounded like it: every read times out.
    #[cfg(unix)]
    fn signal_recorded_process_tree_sync(&self, signal: u32) -> std::io::Result<()> {
        let timeout = ah_core::session_control::SESSION_CONTROL_ACK_TIMEOUT;
        let mut socket = std::os::unix::net::UnixStream::connect(&self.session_socket)?;
        socket.set_read_timeout(Some(timeout))?;
        socket.set_write_timeout(Some(timeout))?;
        let outcome = ah_core::session_control::send_acknowledged_blocking(
            &mut socket,
            &[TaskManagerMessage::Signal(signal)],
            timeout,
        )?;
        outcome.into_result().map(|_| ()).map_err(std::io::Error::other)
    }

    /// Send input directly via the recorder's stdin. The harness starts the
    /// recorder with `/dev/null` as its stdin (so the recorded agent keeps its
    /// PTY), so this always fails; use [`Self::inject_input`].
    pub async fn send_stdin(&mut self, input: &str) -> Result<()> {
        if let Some(ref mut stdin) = self.stdin {
            stdin.write_all(input.as_bytes()).await?;
            stdin.flush().await?;
            Ok(())
        } else {
            bail!("stdin not available");
        }
    }

    /// Check if the recorder process is still running.
    pub fn is_running(&mut self) -> bool {
        match self.process.try_wait() {
            Ok(None) => true,     // Still running
            Ok(Some(_)) => false, // Exited
            Err(_) => false,      // Error checking status
        }
    }

    /// Wait for the recorder to exit with a timeout.
    pub async fn wait_timeout(
        &mut self,
        timeout_duration: Duration,
    ) -> Result<std::process::ExitStatus> {
        timeout(timeout_duration, self.process.wait())
            .await
            .context("Timeout waiting for recorder to exit")?
            .context("Failed to wait for recorder")
    }

    /// The steps the last [`Self::kill`] had to take itself, outside the
    /// recorder's control path ([`TeardownFallback`]).
    pub fn teardown_fallbacks(&self) -> &[TeardownFallback] {
        &self.teardown_fallbacks
    }

    /// Kill the recorder process.
    ///
    /// Asks the recorder, through its control socket, to stop the recorded
    /// process tree (`SIGTERM`), asks again for a forced stop after a bounded
    /// grace period, and reaps the recorder process. Whatever it then has to
    /// do itself is recorded in [`Self::teardown_fallbacks`].
    pub async fn kill(&mut self) -> Result<()> {
        let recorder_pid = self.pid();
        self.teardown_fallbacks.clear();
        #[cfg(unix)]
        let mut tracked_processes = recorder_pid.map(snapshot_process_tree).unwrap_or_default();
        info!(pid = recorder_pid, "Stopping ah agent record process tree");
        self.stdin.take();

        if let Some(status) = self.process.try_wait().context("poll recorder before shutdown")? {
            info!(pid = recorder_pid, %status, "ah agent record had already exited");
        } else {
            let graceful_signal = self.signal_recorded_process_tree(15).await;
            if let Err(error) = &graceful_signal {
                warn!(pid = recorder_pid, %error, "Failed to request graceful child shutdown");
            }

            // The recorded command can exit between the initial process poll
            // and socket delivery. The recorder then removes its socket while
            // completing post-exit AHR work. Refresh the ownership snapshot at
            // that boundary. If no descendant remains, terminate and reap only
            // the recorder wrapper; a missing dead socket is not a cleanup
            // failure. If descendants remain, signal their validated identities
            // directly so a dead control plane cannot leak them.
            #[cfg(unix)]
            let recorder_reaped_after_dead_socket = if graceful_signal.is_err() {
                if let Some(pid) = recorder_pid {
                    for identity in snapshot_process_tree(pid) {
                        if !tracked_processes.iter().any(|tracked| {
                            tracked.pid == identity.pid && tracked.start_time == identity.start_time
                        }) {
                            tracked_processes.push(identity);
                        }
                    }
                }
                let descendants = surviving_processes(&tracked_processes)
                    .into_iter()
                    .filter(|identity| Some(identity.pid) != recorder_pid)
                    .collect::<Vec<_>>();
                if descendants.is_empty() {
                    info!(
                        pid = recorder_pid,
                        "Recorder socket is gone and its tracked child tree is empty; reaping wrapper"
                    );
                    self.process
                        .start_kill()
                        .context("terminate recorder after recorded process exited")?;
                    self.process
                        .wait()
                        .await
                        .context("reap recorder after recorded process exited")?;
                    true
                } else {
                    self.teardown_fallbacks
                        .push(TeardownFallback::SignalledDescendantsAfterDeadSocket);
                    signal_processes(&descendants, libc::SIGTERM);
                    false
                }
            } else {
                false
            };

            #[cfg(not(unix))]
            let recorder_reaped_after_dead_socket = false;

            if !recorder_reaped_after_dead_socket {
                match timeout(Duration::from_secs(4), self.process.wait()).await {
                    Ok(status) => {
                        let status =
                            status.context("wait for recorder after graceful child shutdown")?;
                        info!(pid = recorder_pid, %status, "ah agent record exited gracefully");
                    }
                    Err(_) => {
                        warn!(
                            pid = recorder_pid,
                            "Recorder grace period expired; escalating child tree"
                        );
                        let force_signal = self.signal_recorded_process_tree(9).await;
                        if let Err(error) = &force_signal {
                            warn!(pid = recorder_pid, %error, "Failed to request forced child shutdown");
                        }

                        #[cfg(unix)]
                        if force_signal.is_err() {
                            self.teardown_fallbacks
                                .push(TeardownFallback::KilledTreeAfterFailedForceRequest);
                            signal_processes(&tracked_processes, libc::SIGKILL);
                        }

                        let force_wait = if force_signal.is_err() {
                            Duration::ZERO
                        } else {
                            Duration::from_secs(3)
                        };
                        match timeout(force_wait, self.process.wait()).await {
                            Ok(status) => {
                                let status = status
                                    .context("wait for recorder after forced child shutdown")?;
                                info!(pid = recorder_pid, %status, "ah agent record exited after escalation");
                            }
                            Err(_) => {
                                self.teardown_fallbacks
                                    .push(TeardownFallback::KilledUnresponsiveRecorder);
                                self.process
                                    .start_kill()
                                    .context("force kill unresponsive recorder process")?;
                                self.process.wait().await.context("reap force-killed recorder")?;
                            }
                        }
                    }
                }
            }
        }

        #[cfg(unix)]
        {
            let mut survivors =
                wait_for_processes_to_exit(&tracked_processes, Duration::from_millis(100)).await;
            if !survivors.is_empty() {
                self.teardown_fallbacks.push(TeardownFallback::KilledSurvivorsAfterRecorderExit);
                signal_processes(&survivors, libc::SIGKILL);
                survivors = wait_for_processes_to_exit(&survivors, Duration::from_secs(1)).await;
            }
            if !survivors.is_empty() {
                let pids = survivors.iter().map(|identity| identity.pid).collect::<Vec<_>>();
                bail!(
                    "recorder process {recorder_pid:?} was reaped but tracked descendants survived TERM/KILL escalation: {pids:?}; {}",
                    self.output_log_hint()
                );
            }
        }

        let mut capture_errors = Vec::new();
        if let Some(task) = self.stderr_task.take() {
            if let Err(error) = join_output_capture(task, &self.stderr_log_path, "stderr").await {
                capture_errors.push(error.to_string());
            }
        }
        if let Some(task) = self.stdout_task.take() {
            if let Err(error) = join_output_capture(task, &self.stdout_log_path, "stdout").await {
                capture_errors.push(error.to_string());
            }
        }
        if !capture_errors.is_empty() {
            bail!("recorder output capture cleanup failed: {capture_errors:?}");
        }

        Ok(())
    }
}

impl Drop for RecorderHandle {
    fn drop(&mut self) {
        // Cancellation/panic fallback: ask the live recorder to kill its PTY
        // process group before touching the recorder itself. Normal callers use
        // `kill().await`, which also waits and reaps both ownership layers.
        if let Some(pid) = self.process.id() {
            debug!(
                pid,
                "Dropping RecorderHandle, terminating recorded process tree"
            );
            #[cfg(unix)]
            {
                let tracked_processes = snapshot_process_tree(pid);
                let _ = self.signal_recorded_process_tree_sync(9);
                signal_processes(&tracked_processes, libc::SIGKILL);
                let _ = self.process.start_kill();
            }
            #[cfg(not(unix))]
            let _ = self.process.start_kill();
        }

        if let Some(task) = self.stderr_task.take() {
            task.abort();
        }
        if let Some(task) = self.stdout_task.take() {
            task.abort();
        }

        // Clean up the session socket if we own it
        if self.owns_session_socket && self.session_socket.exists() {
            debug!(
                "Cleaning up session socket: {}",
                self.session_socket.display()
            );
            let _ = std::fs::remove_file(&self.session_socket);
        }
    }
}

/// Builder for RecorderHandle with fluent API.
#[derive(Debug, Clone, Default)]
pub struct RecorderBuilder {
    /// The agent command to record.
    pub agent_cmd: Option<String>,

    /// The working directory for the agent.
    pub working_dir: Option<PathBuf>,

    /// Configuration options for the recorder.
    pub options: RecorderOptions,
}

impl RecorderBuilder {
    /// Create a new builder.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set the agent command to record.
    pub fn agent_cmd(mut self, cmd: impl Into<String>) -> Self {
        self.agent_cmd = Some(cmd.into());
        self
    }

    /// Set the working directory.
    pub fn working_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.working_dir = Some(dir.into());
        self
    }

    /// Set the output .ahr file path.
    pub fn out_file(mut self, path: impl Into<PathBuf>) -> Self {
        self.options.out_file = Some(path.into());
        self
    }

    /// Set the task manager socket path.
    pub fn task_manager_socket(mut self, path: impl Into<PathBuf>) -> Self {
        self.options.task_manager_socket = Some(path.into());
        self
    }

    /// Enable headless mode.
    pub fn headless(mut self) -> Self {
        self.options.headless = true;
        self
    }

    /// Set custom session socket path (`--session-socket`).
    pub fn session_socket(mut self, path: impl Into<PathBuf>) -> Self {
        self.options.session_socket = Some(path.into());
        self
    }

    /// Add an environment variable.
    pub fn env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.options.env_vars.push((key.into(), value.into()));
        self
    }

    /// Set terminal columns.
    pub fn cols(mut self, cols: u16) -> Self {
        self.options.cols = Some(cols);
        self
    }

    /// Set terminal rows.
    pub fn rows(mut self, rows: u16) -> Self {
        self.options.rows = Some(rows);
        self
    }

    /// Spawn the recorder process.
    pub async fn spawn(self) -> Result<RecorderHandle> {
        let agent_cmd = self.agent_cmd.context("agent_cmd is required")?;
        let working_dir = self.working_dir.unwrap_or_else(|| PathBuf::from("."));

        RecorderHandle::spawn(&agent_cmd, &working_dir, self.options).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::io::Write as _;

    /// The environment prefix and the argv must come out of ONE tokenization,
    /// and the split must stop at the executable — a later `key=value` ARGUMENT
    /// (codex passes several) is not environment.
    #[test]
    fn split_recorder_command_separates_environment_from_argv() {
        let (env, argv) = split_recorder_command(
            "NO_COLOR= HOME='/tmp/a b' GEMINI_API_KEY=test-session gemini --yolo -c model=x",
        )
        .expect("split");

        assert_eq!(
            env,
            vec![
                ("NO_COLOR".to_string(), String::new()),
                ("HOME".to_string(), "/tmp/a b".to_string()),
                ("GEMINI_API_KEY".to_string(), "test-session".to_string()),
            ]
        );
        assert_eq!(
            argv,
            vec![
                "gemini".to_string(),
                "--yolo".to_string(),
                "-c".to_string(),
                "model=x".to_string(),
            ],
            "assignments AFTER the executable are arguments, not environment",
        );
    }

    /// REGRESSION (Windows): the recorded child must not be routed through
    /// git-bash `sh`, which resolves a bare command name by exact filename and
    /// ignores `PATHEXT` — so a `.cmd`-only agent (gemini/qwen on the DIY
    /// toolchain) died with `command not found` (exit 127) before the recorder's
    /// session socket existed. Unix keeps the `sh -c` form unchanged.
    #[test]
    fn recorded_child_command_bypasses_the_shell_on_windows() {
        let agent_cmd = "HOME=/tmp/x gemini --yolo";
        let mut cmd = Command::new("ah");
        push_recorded_child_command(&mut cmd, agent_cmd).expect("push child command");

        let args: Vec<String> =
            cmd.as_std().get_args().map(|arg| arg.to_string_lossy().into_owned()).collect();

        if cfg!(windows) {
            assert_eq!(
                args,
                vec!["--".to_string(), "gemini".to_string(), "--yolo".to_string()],
            );
        } else {
            assert_eq!(
                args,
                vec![
                    "--".to_string(),
                    "sh".to_string(),
                    "-c".to_string(),
                    agent_cmd.to_string(),
                ],
            );
        }
    }

    /// A command string with no executable must fail loudly rather than spawn a
    /// recorder with an empty argv.
    #[test]
    fn recorded_child_command_rejects_an_environment_only_command() {
        let agent_cmd = "HOME=/tmp/x";
        let mut cmd = Command::new("ah");
        let result = push_recorded_child_command(&mut cmd, agent_cmd);
        if cfg!(windows) {
            assert!(result.is_err(), "environment-only command must be rejected");
        } else {
            assert!(result.is_ok(), "unix keeps handing the string to sh -c");
        }
    }

    /// Tests RecorderOptions default values.
    #[test]
    fn test_recorder_options_default() {
        let options = RecorderOptions::default();
        assert!(options.out_file.is_none());
        assert!(options.task_manager_socket.is_none());
        assert!(!options.headless);
        assert!(options.session_socket.is_none());
        assert!(options.env_vars.is_empty());
    }

    /// Tests RecorderBuilder fluent API.
    #[test]
    fn test_recorder_builder_fluent() {
        let builder = RecorderBuilder::new()
            .agent_cmd("mock-agent")
            .working_dir("/tmp")
            .out_file("/tmp/test.ahr")
            .headless()
            .cols(120)
            .rows(40);

        assert_eq!(builder.agent_cmd, Some("mock-agent".to_string()));
        assert_eq!(builder.working_dir, Some(PathBuf::from("/tmp")));
        assert_eq!(
            builder.options.out_file,
            Some(PathBuf::from("/tmp/test.ahr"))
        );
        assert!(builder.options.headless);
        assert_eq!(builder.options.cols, Some(120));
        assert_eq!(builder.options.rows, Some(40));
    }

    /// The agent a harness recorder starts has its PTY as stdin, not a pipe:
    /// a recorded launch hands a piped stdin to the agent, and a TUI agent
    /// (Codex) refuses to start without a terminal on stdin. Runs the real
    /// `ah agent record` (no mock) with a shell agent that reports whether its
    /// stdin is a terminal.
    #[cfg(unix)]
    #[tokio::test]
    async fn test_recorded_agent_stdin_is_its_terminal() -> Result<()> {
        let temp = tempfile::TempDir::new()?;
        let marker = temp.path().join("stdin-kind");
        let agent = format!(
            "if [ -t 0 ]; then echo terminal > '{m}'; else echo not-a-terminal > '{m}'; fi",
            m = marker.display()
        );
        let mut recorder = RecorderBuilder::new()
            .agent_cmd(agent)
            .working_dir(temp.path())
            .out_file(temp.path().join("session.ahr"))
            .headless()
            .spawn()
            .await?;
        let hint = recorder.output_log_hint();
        let status = recorder
            .wait_timeout(Duration::from_secs(60))
            .await
            .with_context(|| format!("recorder did not exit; {hint}"))?;
        let kind = std::fs::read_to_string(&marker)
            .with_context(|| format!("the agent wrote no marker (recorder {status}); {hint}"))?;
        assert_eq!(
            kind.trim(),
            "terminal",
            "the recorded agent's stdin; {hint}"
        );
        Ok(())
    }

    /// Tests RecorderBuilder fails without agent_cmd.
    #[tokio::test]
    async fn test_recorder_builder_requires_agent_cmd() {
        let result = RecorderBuilder::new().working_dir("/tmp").spawn().await;

        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("agent_cmd"));
    }

    /// A recorder whose recorded command already exited can outlive its session
    /// socket while flushing final artifacts. Teardown must reap that wrapper and
    /// prove its captured tree empty without treating the dead socket as a leak.
    #[cfg(unix)]
    #[tokio::test]
    async fn test_kill_accepts_dead_socket_after_recorded_tree_exits() -> Result<()> {
        use std::fs::{self, OpenOptions};
        use std::io::Write;
        use std::process::Stdio;

        let log_dir =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-logs/recorder-lifecycle");
        fs::create_dir_all(&log_dir)?;
        let log_path = log_dir.join(format!(
            "dead-socket-empty-tree-{}-{}.log",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        fs::write(&log_path, "starting dead-socket empty-tree regression\n")?;
        let log_hint = || {
            let size = fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0);
            format!("log={} ({size} bytes)", log_path.display())
        };

        let temp = tempfile::TempDir::new()?;
        let dead_socket = temp.path().join("already-removed.sock");
        let child = Command::new("sleep")
            .arg("300")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .with_context(|| format!("spawn recorder-wrapper fixture; {}", log_hint()))?;
        let pid = child.id().context("fixture process has no PID")?;
        let test_pgid = unsafe { libc::getpgrp() };
        let child_pgid = unsafe { libc::getpgid(pid as libc::pid_t) };
        anyhow::ensure!(
            child_pgid == test_pgid,
            "fixture must share the test process group to prove no group signal is used; {}",
            log_hint()
        );

        let mut recorder = RecorderHandle {
            process: child,
            session_socket: dead_socket,
            owns_session_socket: false,
            task_manager_socket: None,
            ahr_file: None,
            stderr_log_path: log_path.clone(),
            stdout_log_path: log_path.clone(),
            stdin: None,
            stderr_task: None,
            stdout_task: None,
            teardown_fallbacks: Vec::new(),
        };
        recorder
            .kill()
            .await
            .with_context(|| format!("reap dead-socket recorder fixture; {}", log_hint()))?;
        let process_alive = unsafe { libc::kill(pid as libc::pid_t, 0) } == 0;
        writeln!(
            OpenOptions::new().append(true).open(&log_path)?,
            "fixture_pid={pid}\ntest_pgid={test_pgid}\nchild_pgid={child_pgid}\nprocess_alive={process_alive}"
        )?;
        anyhow::ensure!(
            !process_alive,
            "dead-socket recorder fixture remained alive; {}",
            log_hint()
        );
        anyhow::ensure!(
            !recorder.is_running(),
            "dead-socket recorder fixture was not reaped; {}",
            log_hint()
        );
        Ok(())
    }

    /// Stale identities and the caller PID must be rejected before any direct
    /// cleanup signal is issued.
    #[cfg(unix)]
    #[test]
    fn test_signal_process_identity_rejects_stale_and_caller_pids() -> Result<()> {
        use std::fs::OpenOptions;
        use std::process::{Command as StdCommand, Stdio};

        let (log_path, _) = recorder_output_log_paths()?;
        let hint = || output_log_hint(&log_path);
        let caller_pid = std::process::id();
        let system = System::new_all();
        let caller = system
            .process(SysPid::from_u32(caller_pid))
            .with_context(|| format!("capture caller identity; {}", hint()))?;
        let caller_identity = process_identity(caller_pid, caller.start_time(), 0);
        let caller_accepted = signal_process_identity(&caller_identity, libc::SIGTERM);

        let mut child = StdCommand::new("sleep")
            .arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .with_context(|| format!("spawn stale-PID fixture; {}", hint()))?;
        let child_pid = child.id();
        let mut stale_identity = match snapshot_process_tree(child_pid)
            .into_iter()
            .find(|identity| identity.pid == child_pid)
        {
            Some(identity) => identity,
            None => {
                let _ = child.kill();
                let _ = child.wait();
                bail!("capture stale-PID fixture identity; {}", hint());
            }
        };
        stale_identity.start_time = stale_identity.start_time.saturating_add(1);
        let stale_accepted = signal_process_identity(&stale_identity, libc::SIGKILL);
        let child_state = child.try_wait();
        let _ = child.kill();
        let _ = child.wait();
        let child_survived = child_state
            .with_context(|| format!("query stale-PID fixture; {}", hint()))?
            .is_none();

        writeln!(
            OpenOptions::new().append(true).open(&log_path)?,
            "caller_accepted={caller_accepted}\nstale_accepted={stale_accepted}\nchild_survived={child_survived}"
        )?;
        anyhow::ensure!(!caller_accepted, "caller PID was signalable; {}", hint());
        anyhow::ensure!(!stale_accepted, "stale PID was signalable; {}", hint());
        anyhow::ensure!(
            child_survived,
            "stale identity killed the owned fixture; {}",
            hint()
        );
        Ok(())
    }

    /// Batch teardown must perform one host process-table refresh regardless of
    /// descendant count. Repeating `System::new_all()` per PID made a failed agy
    /// run spend almost a minute rejecting already-dead descendants.
    #[cfg(unix)]
    #[test]
    fn test_signal_processes_reuses_one_process_snapshot() -> Result<()> {
        use std::fs::OpenOptions;

        let (log_path, _) = recorder_output_log_paths()?;
        let hint = || output_log_hint(&log_path);
        let caller_pid = std::process::id();
        let system = System::new_all();
        let caller = system
            .process(SysPid::from_u32(caller_pid))
            .with_context(|| format!("capture caller identity; {}", hint()))?;
        let identities = vec![process_identity(caller_pid, caller.start_time(), 0); 256];

        PROCESS_SYSTEM_SNAPSHOT_COUNT.with(|count| count.set(0));
        signal_processes(&identities, libc::SIGTERM);
        let snapshot_count = PROCESS_SYSTEM_SNAPSHOT_COUNT.with(std::cell::Cell::get);
        writeln!(
            OpenOptions::new().append(true).open(&log_path)?,
            "identity_count={}\nsnapshot_count={snapshot_count}",
            identities.len()
        )?;

        anyhow::ensure!(
            snapshot_count == 1,
            "batch signaling refreshed the process table {snapshot_count} times; {}",
            hint()
        );
        Ok(())
    }

    /// Recorder diagnostics must retain the exact byte stream, including output
    /// that is not valid UTF-8, in a unique nonempty artifact.
    #[tokio::test]
    async fn test_output_capture_persists_exact_stream_bytes() -> Result<()> {
        let (stderr_path, stdout_path) = recorder_output_log_paths()?;
        let initial = std::fs::read(&stderr_path)?;
        let payload = b"real recorder failure: accept4: EMFILE\n\xff\0tail\n";
        let (mut writer, reader) = tokio::io::duplex(1024);
        let capture = spawn_output_capture(reader, stderr_path.clone(), "stderr");

        writer.write_all(payload).await.with_context(|| {
            format!(
                "write recorder output fixture; {}",
                output_log_hint(&stderr_path)
            )
        })?;
        drop(writer);
        capture.await.with_context(|| {
            format!(
                "join recorder output capture; {}",
                output_log_hint(&stderr_path)
            )
        })?;

        let captured = std::fs::read(&stderr_path).with_context(|| {
            format!(
                "read recorder output capture; {}",
                output_log_hint(&stderr_path)
            )
        })?;
        anyhow::ensure!(
            captured == [initial, payload.to_vec()].concat(),
            "recorder output capture changed bytes; {}",
            output_log_hint(&stderr_path)
        );
        anyhow::ensure!(
            stderr_path != stdout_path,
            "recorder output streams reused one artifact: stderr={} stdout={}",
            stderr_path.display(),
            stdout_path.display()
        );
        Ok(())
    }

    /// Tests SnapshotResponse default values.
    #[test]
    fn test_snapshot_response_default() {
        let response = SnapshotResponse::default();
        assert_eq!(response.byte_offset, 0);
        assert_eq!(response.line_number, 0);
        assert!(response.screen_content.is_none());
    }
}
