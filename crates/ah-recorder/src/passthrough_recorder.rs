// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Passthrough recorder API for PTY command execution with session socket support.
//!
//! This module provides a reusable API for recording PTY sessions with optional
//! session socket support for multi-follower observation. It can be instantiated
//! multiple times in the same process, making it suitable for both CLI and
//! programmatic use cases.
//!
//! # Architecture
//!
//! ```text
//! ┌─────────────────────────────────────────────────────────────┐
//! │ PassthroughRecorder                                         │
//! │                                                              │
//! │  ┌──────────────┐   PTY Events   ┌─────────────────────┐  │
//! │  │  PTY Process │ ──────────────> │  Event Processor    │  │
//! │  │  (Command)   │                 │  - Recording        │  │
//! │  └──────────────┘                 │  - Broadcasting     │  │
//! │                                    └─────────────────────┘  │
//! │                                              │               │
//! │                                              v               │
//! │  ┌────────────────────────────────────────────────────────┐│
//! │  │ Session Socket (Optional)                              ││
//! │  │                                                         ││
//! │  │  ┌─────────────┐      ┌──────────────────────┐       ││
//! │  │  │  Backlog    │──────>│  Follower 1         │       ││
//! │  │  │  (5s window)│      └──────────────────────┘       ││
//! │  │  └─────────────┘      ┌──────────────────────┐       ││
//! │  │         │──────────────>│  Follower 2         │       ││
//! │  │         │              └──────────────────────┘       ││
//! │  │         └──────────────>  Follower N                  ││
//! │  └────────────────────────────────────────────────────────┘│
//! └─────────────────────────────────────────────────────────────┘
//! ```
//!
//! # Features
//!
//! - **Multi-follower support**: Multiple clients can connect to the same session
//!   socket and receive synchronized PTY output
//! - **Backlog preservation**: Late-joining followers receive recent output history
//!   (configurable retention window, default 5 seconds after command completion)
//! - **Bidirectional communication**: Followers can inject input and resize events
//! - **Optional recording**: Can record to .ahr file format or run without recording
//! - **Multiple instances**: Designed to support multiple recorders in same process
//!
//! # Example Usage
//!
//! ```no_run
//! use ah_recorder::passthrough_recorder::{PassthroughRecorder, PassthroughRecorderConfig};
//! use std::path::PathBuf;
//!
//! #[tokio::main]
//! async fn main() -> anyhow::Result<()> {
//!     let config = PassthroughRecorderConfig {
//!         command: "bash".to_string(),
//!         args: vec!["-c".to_string(), "echo Hello".to_string()],
//!         env_vars: vec![],
//!         session_socket_path: Some(PathBuf::from("/tmp/session.sock")),
//!         pty_cols: 120,
//!         pty_rows: 40,
//!         out_file: Some(PathBuf::from("/tmp/recording.ahr")),
//!         brotli_q: 4,
//!         ..Default::default()
//!     };
//!
//!     let mut recorder = PassthroughRecorder::start(config).await?;
//!     let result = recorder.run().await?;
//!
//!     println!("Command exited with: {:?}", result.exit_status);
//!     println!("Output bytes: {}, lines: {}", result.stats.total_output_bytes, result.stats.total_lines);
//!     Ok(())
//! }
//! ```

use crate::apply_recorded_child_logging_defaults;
use crate::command_exec::{SpawnAck, SpawnRequest};
#[cfg(unix)]
use crate::pty_utils::{PtyMasterHandle, PtyMasterReader, PtyMasterWriter};
use crate::screen_snapshot::{ScreenModel, ScreenText};
use crate::{AhrWriter, PtyEvent, RecordingSession, WriterConfig};
#[cfg(not(windows))]
use crate::{PtyRecorder, PtyRecorderConfig};
use ah_core::session_identity::{SpawnIdentity, guard_agent_spawn};
use ah_core::task_manager_wire::{
    SESSION_CONTROL_APPLIED, SESSION_CONTROL_NOT_APPLIED, SessionControlAckPayload,
    TaskManagerMessage,
};
use ah_domain_types::redact_cli_args_for_diagnostics;
use ah_ipc::IpcListener;
use ah_passthrough_protocol::{FollowerToServer, ServerToFollower};
use anyhow::{Context, Result};
use std::collections::{HashMap, VecDeque};
#[cfg(unix)]
use std::io;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::sync::{Notify, broadcast, mpsc};
use tokio::time::Duration;
use tracing::{debug, error, info, trace, warn};

/// Nonblocking external PTY masters report idle periods as `WouldBlock`.
/// Bound the retry rate so a quiet remote agent does not consume a CPU core.
#[cfg(unix)]
const EXTERNAL_PTY_IDLE_RETRY_DELAY: Duration = Duration::from_millis(10);

/// Bound native semantic events queued ahead of the recorder's fusion loop.
/// Backpressure is preferable to allowing a fast watcher to exhaust memory.
const SESSION_EVENT_FEED_CAPACITY: usize = 512;

#[cfg(unix)]
async fn wait_before_external_pty_retry() {
    tokio::time::sleep(EXTERNAL_PTY_IDLE_RETRY_DELAY).await;
}

/// Return type of the Windows `spawn_piped_backend` path — factored out so
/// clippy's `type_complexity` lint has a name to render.
#[cfg(windows)]
type PipedBackend = (
    Option<Box<dyn std::io::Write + Send>>,
    std::thread::JoinHandle<Result<()>>,
    Box<dyn portable_pty::ChildKiller + Send + Sync>,
    mpsc::UnboundedReceiver<PtyEvent>,
    Arc<std::sync::Mutex<Vec<std::thread::JoinHandle<()>>>>,
);

#[cfg(windows)]
enum PipedChild {
    Uncontained(std::process::Child),
    Contained(ah_proc_contain::windows::WindowsCommandProcess),
}

#[cfg(windows)]
impl PipedChild {
    fn id(&self) -> u32 {
        match self {
            Self::Uncontained(child) => child.id(),
            Self::Contained(child) => child.id(),
        }
    }
    fn stdout(&mut self) -> Option<std::process::ChildStdout> {
        match self {
            Self::Uncontained(child) => child.stdout.take(),
            Self::Contained(child) => child.stdout.take(),
        }
    }
    fn stderr(&mut self) -> Option<std::process::ChildStderr> {
        match self {
            Self::Uncontained(child) => child.stderr.take(),
            Self::Contained(child) => child.stderr.take(),
        }
    }
    fn wait(&mut self) -> std::io::Result<std::process::ExitStatus> {
        match self {
            Self::Uncontained(child) => child.wait(),
            Self::Contained(child) => child.wait(),
        }
    }
}

#[cfg(windows)]
#[derive(Clone, Debug)]
struct CommandJobKiller(ah_proc_contain::windows::WindowsCommandJob);

#[cfg(windows)]
impl portable_pty::ChildKiller for CommandJobKiller {
    fn kill(&mut self) -> std::io::Result<()> {
        self.0.terminate_and_wait(Duration::from_secs(10))
    }
    fn clone_killer(&self) -> Box<dyn portable_pty::ChildKiller + Send + Sync> {
        Box::new(self.clone())
    }
}

/// Whether [`retry_failed_start_retirement`] has any cleanup capability to act
/// on for this error.
///
/// This is the pure classification half, performing no cleanup, so a caller can
/// account for a failed launch *before* — or without — attempting retirement.
/// `retry_failed_start_retirement` cannot be used for that: it retires as a
/// side effect of answering, so calling it merely to classify would consume the
/// very capability the caller still intends to drive.
///
/// `false` means the error carries no supported cleanup capability. As with
/// [`retry_failed_start_retirement`], that is not proof that the failed
/// allocation had no external effects.
pub fn failed_start_carries_retirement_capability(error: &anyhow::Error) -> bool {
    #[cfg(windows)]
    if error
        .downcast_ref::<ah_proc_contain::windows::WindowsCommandSpawnError>()
        .is_some()
    {
        return true;
    }
    let _ = error;
    false
}

/// Retry a retained allocation failure through its original capabilities.
/// `None` means the error carries no supported cleanup capability; it is not
/// proof that an arbitrary failed allocation had no external effects.
///
/// The set of errors answered here must stay in agreement with
/// [`failed_start_carries_retirement_capability`].
pub fn retry_failed_start_retirement(error: &anyhow::Error) -> Option<Result<()>> {
    #[cfg(windows)]
    if let Some(error) = error.downcast_ref::<ah_proc_contain::windows::WindowsCommandSpawnError>()
    {
        return Some(error.retire(Duration::from_secs(10)).map_err(Into::into));
    }
    let _ = error;
    None
}

/// Observe a session's process exit before its remaining jobs are retired.
#[derive(Debug, Clone)]
pub struct SessionExitObserver {
    /// Launch-resolved context, kept outside the workload environment.
    pub context: std::path::PathBuf,
    /// Called before retirement with that context and the session id.
    pub observe: fn(&std::path::Path, &str),
}

/// Configuration for the passthrough recorder
#[derive(Debug, Clone)]
pub struct PassthroughRecorderConfig {
    /// Observe an exited session before finalization terminates its remaining jobs.
    pub before_teardown: Option<(String, SessionExitObserver)>,
    /// Require owned process-tree and capture-task retirement rather than
    /// best-effort recording finalization. Used for ACP terminal ownership;
    /// a release timeout must retain the still-running recorder and retry.
    /// Remote command-exec's legacy exit frame is not a tree-retirement proof.
    pub require_confirmed_retirement: bool,
    /// Fault injection at the real piped capture coordinator, before/after
    /// root retirement. Component tests only; never compiled into production.
    #[cfg(all(test, windows))]
    test_capture_failure_before_retirement: Option<bool>,
    /// Command to execute
    pub command: String,

    /// Arguments to pass to the command
    pub args: Vec<String>,

    /// Environment variables (KEY=VALUE pairs)
    pub env_vars: Vec<(String, String)>,

    /// Variables the recorded child must not inherit from this process,
    /// unless `env_vars` sets them — see
    /// [`crate::pty::PtyRecorderConfig::env_remove`], which this carries.
    pub env_remove: Vec<String>,

    /// Whether this recording is **non-interactive** — see
    /// [`crate::pty::PtyRecorderConfig::non_interactive`], whose contract
    /// this carries into the passthrough recorder's own spawn paths.
    pub non_interactive: bool,

    /// Working directory for the spawned child. When `None`, the child inherits
    /// the recorder process's current directory. This is carried on the
    /// per-spawn configuration instead of mutating the process-global cwd so
    /// concurrent recorders cannot redirect one another's children.
    pub cwd: Option<PathBuf>,

    /// Path to session socket for follower connections (optional)
    pub session_socket_path: Option<PathBuf>,

    /// PTY columns
    pub pty_cols: u16,

    /// PTY rows
    pub pty_rows: u16,

    /// Output file path for .ahr recording (optional)
    pub out_file: Option<PathBuf>,

    /// Append to `out_file` instead of creating it: this recorder continues
    /// a session another runner recorded.
    pub append_recording: bool,

    /// Brotli compression quality (0-11)
    pub brotli_q: u32,

    /// Maximum number of frames to keep in session socket backlog
    pub session_socket_max_frames: usize,

    /// Maximum bytes to keep in session socket backlog
    pub session_socket_max_bytes: usize,

    /// Timeout for sending to slow followers (milliseconds)
    pub follower_send_timeout_ms: u64,

    /// Grace period to keep session socket open after command exits (milliseconds)
    /// This allows late-joining followers to retrieve backlog even after completion
    pub session_socket_grace_period_ms: u64,

    /// Optional buffer to capture output content (for programmatic retrieval).
    /// If provided, all PTY output will be appended to this buffer.
    /// This is separate from the session socket backlog and persists after completion.
    pub output_buffer: Option<Arc<Mutex<Vec<u8>>>>,

    /// Optional byte cap for [`Self::output_buffer`].
    ///
    /// When set, the buffer keeps only the newest `N` bytes. The AHR recording
    /// and session socket backlog are unaffected; this only bounds auxiliary
    /// programmatic capture used for summaries and error tails.
    pub output_buffer_max_bytes: Option<usize>,

    /// SC17: when set, the recorder will spawn an in-process raw TLS MITM
    /// LLM proxy on this address before launching the agent and tear it
    /// down on agent exit.
    ///
    /// The proxy startup currently has to be done by the caller because
    /// `ah-recorder` deliberately does not depend on `llm-api-proxy`
    /// (which would bring in a large transitive graph). The contract is:
    ///
    /// 1. The caller binds the port, spins up the proxy, sets
    ///    `mitm_proxy_listen` to the bound `SocketAddr`, and populates
    ///    `mitm_proxy_env` from the proxy's listen addr. The recorder
    ///    merges `mitm_proxy_env` into the spawned agent's environment
    ///    so the agent's LLM client connects to the local proxy
    ///    instead of the real provider.
    /// 2. The caller's drop-handle for the proxy lives at the same
    ///    scope as the recorder, so the proxy lifecycle is bounded by
    ///    the recorder lifecycle.
    ///
    /// When `None`, the recorder does not perform any LLM-proxy env
    /// injection — useful for tests and for PTY-only recordings.
    ///
    /// See specs/SC8-In-VM-Recording.md §"MITM LLM proxy" and
    /// milestones/LLM-API-Proxy-MITM.status.md for the full design.
    pub mitm_proxy_listen: Option<SocketAddr>,

    /// SC17: provider-pointing environment variable map computed from
    /// the proxy's listen address. The recorder merges these into the
    /// agent process's env at spawn time.
    ///
    /// Conventional entries (the caller should compute these from
    /// `mitm_proxy_listen`):
    ///
    /// - `OPENAI_API_BASE`, `OPENAI_BASE_URL` → `http://127.0.0.1:<port>/v1`
    /// - `ANTHROPIC_API_URL`, `ANTHROPIC_BASE_URL` → `http://127.0.0.1:<port>`
    /// - `GEMINI_API_BASE` → `http://127.0.0.1:<port>`
    /// - (caller may add provider-specific entries; the recorder
    ///   forwards them all unchanged)
    ///
    /// When `None`, no proxy env vars are injected.
    pub mitm_proxy_env: Option<HashMap<String, String>>,

    /// SC17: absolute path to the command-trace shim binary
    /// (`/usr/local/lib/ah-trace-shim.so` on Linux,
    /// `/usr/local/lib/ah-trace-shim.dylib` on macOS).
    ///
    /// When set, the recorder injects the shim into the spawned agent's
    /// environment via the platform-appropriate dynamic-loader variable:
    ///
    /// - Linux  → `LD_PRELOAD=<path>` (prepended to any existing value)
    /// - macOS  → `DYLD_INSERT_LIBRARIES=<path>` (prepended to any
    ///   existing value)
    ///
    /// When `None`, no shim is injected and the agent runs without
    /// command-trace interposition — recording continues with PTY and
    /// session-file observers only.
    ///
    /// See specs/Command-Execution-Tracing.md for the shim's
    /// contract.
    pub trace_shim_path: Option<PathBuf>,

    /// M13: the OS identity the spawned child must run as.
    ///
    /// [`SpawnIdentity::InheritCallerToken`] — the default, and correct
    /// for every caller that is already running as the right user (a
    /// developer's `ah task`, the test suite, the whole Unix path).
    ///
    /// [`SpawnIdentity::RunAs`] carries an identity resolved by
    /// `ah_cli::server::session_identity` through M13's three-source
    /// precedence, and is what a service-hosted daemon must supply.
    ///
    /// The field is deliberately not an `Option`: [`PassthroughRecorder::start`]
    /// asks the operating system whether *it* is holding a machine
    /// service token and refuses to spawn when the answer is yes and no
    /// identity was resolved. That check is the structural form of
    /// M13's "no code path spawns an agent with the service token" — a
    /// call site added tomorrow is covered without being enumerated,
    /// because the refusal does not depend on the call site telling the
    /// truth. See `ah_core::session_identity`.
    pub spawn_identity: SpawnIdentity,

    /// M4: workspace root for the executor-side eager file-link resolver.
    ///
    /// When set, the recorder builds a workspace filename index (honoring
    /// ignore rules) at start and scans PTY output for path tokens, appending
    /// resolved link spans to the AHR as `RecAgentEvent` (`EVENT_TAG_LINK_SPANS`)
    /// records alongside the `RecData`. When `None`, no link resolution is
    /// performed and recordings stay byte-identical. See
    /// `specs/Click-To-Open-File.md`.
    pub link_resolver_root: Option<PathBuf>,

    /// The session's OpenTelemetry span bridge
    /// (`specs/OpenTelemetry-Observability-Export.md`), attached to the
    /// recording session so the snapshots it registers bracket the traced
    /// commands, and shown every session-info record
    /// ([`PassthroughRecorder::write_session_info_record`]). The caller feeds
    /// it the rest (its typed session events and command trace) and finishes
    /// it. `None` records without one.
    pub telemetry: Option<crate::telemetry::RecorderTelemetry>,

    /// Counts every write to the agent's PTY for the upgrade input rule
    /// (`specs/Live-Upgrades.md` § Stop and resume, step 2;
    /// [`crate::input_gate`]). `None` for a recording nothing upgrades.
    pub input_gate: Option<Arc<crate::input_gate::InputGate>>,

    /// Set by a runner that is stopping its agent to be replaced
    /// ([`crate::handover`]): the agent's exit is then the hand-over, not the
    /// session's. `None` for a recording nothing replaces.
    pub handover: Option<Arc<crate::handover::HandoverSignal>>,
    /// The session cgroup's `cgroup.procs` the agent joins before it
    /// executes ([`PtyRecorderConfig::session_cgroup_join`]). Honoured by the
    /// Unix PTY backend only.
    pub session_cgroup_join: Option<PathBuf>,
}

/// Sendable handle used to stop a running [`PassthroughRecorder`].
///
/// The recorder itself is intentionally `!Send`, but VM/executor callers run it
/// on a dedicated OS thread and still need to cancel it when the controlling RPC
/// stream disappears. This handle carries only thread-safe primitives so the
/// owner of the outer task can request shutdown without touching recorder state
/// directly.
#[derive(Clone, Debug)]
pub struct PassthroughRecorderShutdown {
    running: Arc<AtomicBool>,
    notify: Arc<Notify>,
    /// The recorder's hand-over mark, when it has one.
    handover: Option<Arc<crate::handover::HandoverSignal>>,
}

impl PassthroughRecorderShutdown {
    /// Request graceful shutdown and wake the recorder event loop if it is idle.
    ///
    /// This is a request to end the session, so it cancels a hand-over that was
    /// armed (`specs/Live-Upgrades.md` § Stop and resume, step 3): a Stop that
    /// arrives after the fence ends the session instead of being turned into a
    /// hand-over. The runner retires its own agent with
    /// [`Self::retire_for_handover`].
    pub fn shutdown(&self) {
        if let Some(signal) = &self.handover {
            signal.cancel();
        }
        self.retire();
    }

    /// Retire the agent's tree as part of the hand-over the runner itself
    /// drives (its quit was not obeyed in time): the exit that follows stays
    /// the hand-over.
    pub fn retire_for_handover(&self) {
        self.retire();
    }

    fn retire(&self) {
        info!("Shutdown requested");
        self.running.store(false, Ordering::SeqCst);
        self.notify.notify_one();
    }
}

impl Default for PassthroughRecorderConfig {
    fn default() -> Self {
        Self {
            before_teardown: None,
            require_confirmed_retirement: false,
            #[cfg(all(test, windows))]
            test_capture_failure_before_retirement: None,
            command: String::new(),
            args: Vec::new(),
            env_vars: Vec::new(),
            env_remove: Vec::new(),
            non_interactive: false,
            cwd: None,
            session_socket_path: None,
            pty_cols: 120,
            pty_rows: 40,
            out_file: None,
            append_recording: false,
            brotli_q: 4,
            session_socket_max_frames: 1_024,
            session_socket_max_bytes: 4 * 1024 * 1024, // 4 MiB
            follower_send_timeout_ms: 500,
            session_socket_grace_period_ms: 5000, // 5 seconds
            output_buffer: None,
            output_buffer_max_bytes: None,
            mitm_proxy_listen: None,
            mitm_proxy_env: None,
            trace_shim_path: None,
            spawn_identity: SpawnIdentity::InheritCallerToken,
            link_resolver_root: None,
            telemetry: None,
            input_gate: None,
            handover: None,
            session_cgroup_join: None,
        }
    }
}

fn append_to_output_buffer(buffer: &Arc<Mutex<Vec<u8>>>, data: &[u8], max_bytes: Option<usize>) {
    let Ok(mut guard) = buffer.lock() else {
        return;
    };

    match max_bytes {
        Some(0) => guard.clear(),
        Some(max_bytes) if data.len() >= max_bytes => {
            guard.clear();
            guard.extend_from_slice(&data[data.len() - max_bytes..]);
        }
        Some(max_bytes) => {
            let overflow = guard.len().saturating_add(data.len()).saturating_sub(max_bytes);
            if overflow > 0 {
                let drain_len = overflow.min(guard.len());
                guard.drain(..drain_len);
            }
            guard.extend_from_slice(data);
        }
        None => guard.extend_from_slice(data),
    }
}

/// SC17: build the full env-var list the recorder hands to the spawned
/// child by overlaying [`PassthroughRecorderConfig::mitm_proxy_env`] +
/// the platform-appropriate dynamic-loader var derived from
/// [`PassthroughRecorderConfig::trace_shim_path`] on top of the
/// caller's `env_vars`.
///
/// Order of precedence (later wins):
///
///   1. `config.env_vars` — caller-provided baseline (PWD,
///      AH_CMDTRACE_SOCKET, etc.).
///   2. Recorded-child logging defaults for unset variables (`RUST_LOG=error`,
///      backtraces off), so the child does not inherit verbose daemon logging.
///   3. `config.mitm_proxy_env` entries.
///   4. `LD_PRELOAD` / `DYLD_INSERT_LIBRARIES` derived from
///      `config.trace_shim_path`. If the caller had already set the
///      same variable in `env_vars`, the shim path is *prepended*
///      (preserving the caller's value) to keep stackable-hooks
///      semantics intact.
///
/// Exposed publicly so callers writing their own spawn loops (e.g.
/// `ah-cli/src/server/in_vm_local_services.rs`) can pre-compute the
/// merged env for logging / SC17 capability events.
pub fn compose_recorder_env(config: &PassthroughRecorderConfig) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = config.env_vars.clone();
    apply_recorded_child_logging_defaults(&mut env);

    let upsert = |env: &mut Vec<(String, String)>, key: &str, value: String| {
        if let Some(existing) = env.iter_mut().find(|(k, _)| k == key) {
            existing.1 = value;
        } else {
            env.push((key.to_string(), value));
        }
    };

    if let Some(ref proxy_env) = config.mitm_proxy_env {
        for (key, value) in proxy_env {
            upsert(&mut env, key, value.clone());
        }
    }

    if let Some(ref shim_path) = config.trace_shim_path {
        let shim_str = shim_path.display().to_string();
        #[cfg(target_os = "linux")]
        let var_name = "LD_PRELOAD";
        #[cfg(target_os = "macos")]
        let var_name = "DYLD_INSERT_LIBRARIES";
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        let var_name: &str = ""; // no-op on Windows etc.

        if !var_name.is_empty() {
            let new_value =
                if let Some(existing) = env.iter().find(|(k, _)| k == var_name).map(|(_, v)| v) {
                    // Prepend the shim so an already-injected library
                    // (e.g. agentharborfs's interpose layer) keeps loading.
                    if existing.is_empty() {
                        shim_str
                    } else {
                        format!("{}:{}", shim_str, existing)
                    }
                } else {
                    shim_str
                };
            upsert(&mut env, var_name, new_value);
        }
    }

    env
}

/// SC17: compute the standard provider-base-URL env-var map for a MITM
/// proxy listening at `listen_addr`.
///
/// Returns the canonical set of env vars known to redirect the major
/// LLM provider clients at a localhost endpoint:
///
/// - `OPENAI_API_BASE` / `OPENAI_BASE_URL` → `http://<addr>/v1`
/// - `ANTHROPIC_API_URL` / `ANTHROPIC_BASE_URL` → `http://<addr>`
/// - `GEMINI_API_BASE` / `GOOGLE_GENAI_BASE_URL` → `http://<addr>`
/// - `MISTRAL_API_BASE`, `COHERE_API_BASE`, `GROQ_API_BASE` → `http://<addr>`
///
/// Use this when populating
/// [`PassthroughRecorderConfig::mitm_proxy_env`]. The caller is free to
/// extend or override entries (e.g. add `BEDROCK_*` for AWS-hosted
/// inference) before assigning to the config.
pub fn default_mitm_proxy_env(listen_addr: SocketAddr) -> HashMap<String, String> {
    let base = format!("http://{}", listen_addr);
    let openai_v1 = format!("{}/v1", base);
    let mut env = HashMap::new();
    env.insert("OPENAI_API_BASE".to_string(), openai_v1.clone());
    env.insert("OPENAI_BASE_URL".to_string(), openai_v1.clone());
    env.insert("AZURE_OPENAI_ENDPOINT".to_string(), base.clone());
    env.insert("ANTHROPIC_API_URL".to_string(), base.clone());
    env.insert("ANTHROPIC_BASE_URL".to_string(), base.clone());
    env.insert("GEMINI_API_BASE".to_string(), base.clone());
    env.insert("GOOGLE_GENAI_BASE_URL".to_string(), base.clone());
    env.insert("MISTRAL_API_BASE".to_string(), base.clone());
    env.insert("COHERE_API_BASE".to_string(), base.clone());
    env.insert("GROQ_API_BASE".to_string(), base.clone());
    // Codex / OpenAI Responses API CA env (passed verbatim — the
    // recorder does not own the CA path; that comes from the image's
    // /usr/local/share/ah-mitm/ca.pem at the call site).
    env
}

/// Backlog buffer for session socket followers.
///
/// Stores already-length-prefixed `TaskManagerMessage` byte frames so they
/// can be replayed verbatim to late-joining followers without re-encoding.
///
/// # Recording-byte offset accounting (Session-Sharing M14)
///
/// Alongside the wire-framed bytes, the backlog tracks each frame's *raw PTY
/// output byte count* (`data.len()` for `PtyData`, `0` for control frames like
/// resize/exit). Summing raw counts reproduces the recording's `global_byte_off`
/// coordinate — the same coordinate a moment's `anchor_byte` lives in — because
/// every `PtyData` frame carries exactly the bytes appended to the recording as
/// a `RecData`. From this the backlog derives:
///
/// - [`Self::total_raw_bytes`]: cumulative raw PTY bytes ever pushed (monotonic).
/// - [`Self::earliest_raw_offset`]: absolute recording-byte offset of the
///   earliest surviving byte, advanced by each evicted frame's raw count. This
///   is the value advertised to a freshly-attached follower as its
///   `earliest_buffered_byte` seek floor.
pub struct SessionBacklog {
    /// `(wire-framed bytes, framed len, raw PTY byte count)` per frame.
    frames: VecDeque<(Vec<u8>, usize, usize)>,
    total_bytes: usize,
    /// Cumulative raw PTY output bytes evicted from the front of the ring; this
    /// equals the recording-byte offset of the earliest surviving byte.
    earliest_raw_offset: u64,
    /// Cumulative raw PTY output bytes ever appended (== recording `global_byte_off`).
    total_raw_bytes: u64,
    max_frames: usize,
    max_bytes: usize,
    /// The terminal the stream has produced so far, fed under the same lock as
    /// the frames, so a snapshot and a subscription taken together agree
    /// (Live-Upgrades LU-M3, `specs/Live-Upgrades-M3-Snapshot-Attach-Design.md`).
    screen: ScreenModel,
}

/// The terminal state a late screen follower is painted from.
pub struct ScreenSnapshot {
    /// Escape stream that repaints the screen on an empty terminal of `size`.
    pub bytes: Vec<u8>,
    /// The terminal's size `(cols, rows)` the bytes were drawn for.
    pub size: (u16, u16),
    /// Raw PTY output offset the snapshot stands at: where the live bytes that
    /// follow it start.
    pub raw_offset: u64,
}

impl SessionBacklog {
    /// Create a new backlog with the given retention limits and an 80x24 model.
    pub fn new(max_frames: usize, max_bytes: usize) -> Self {
        Self::with_screen(max_frames, max_bytes, 80, 24)
    }

    /// A backlog whose terminal model is `cols` x `rows`: the agent's grid.
    pub fn with_screen(max_frames: usize, max_bytes: usize, cols: u16, rows: u16) -> Self {
        Self {
            frames: VecDeque::new(),
            total_bytes: 0,
            earliest_raw_offset: 0,
            total_raw_bytes: 0,
            max_frames,
            max_bytes,
            screen: ScreenModel::new(cols, rows),
        }
    }

    /// Feed PTY output into the terminal model. Called for every `PtyData`
    /// frame, in the same order as [`Self::push`].
    pub fn record_output(&mut self, data: &[u8]) {
        self.screen.process(data);
    }

    /// The text of the modelled screen, without formatting.
    pub fn screen_text(&self) -> String {
        self.screen.screen().contents()
    }

    /// The text of the modelled screen, and the same text with every dim cell
    /// blank, read under one lock so they describe the same frame.
    pub fn screen_texts(&self) -> ScreenText {
        ScreenText::of(self.screen.screen())
    }

    /// Resize the terminal model to the agent's new grid.
    pub fn record_resize(&mut self, cols: u16, rows: u16) {
        self.screen.resize(cols, rows);
    }

    /// The terminal state now, as a snapshot a late screen follower paints
    /// from. Its `raw_offset` is the cumulative output the model has seen.
    pub fn screen_snapshot(&self) -> ScreenSnapshot {
        ScreenSnapshot {
            bytes: self.screen.snapshot(),
            size: self.screen.size(),
            raw_offset: self.total_raw_bytes,
        }
    }

    /// Append a fully-framed (length-prefixed) byte sequence to the backlog,
    /// evicting oldest entries to satisfy the retention limits.
    ///
    /// `raw_bytes` is the number of raw PTY output bytes this frame represents in
    /// the recording's `Data` coordinate — `data.len()` for a `PtyData` frame,
    /// `0` for control frames (resize/exit). Passing the wrong value would skew
    /// the advertised [`Self::earliest_raw_offset`] floor.
    pub fn push(&mut self, frame: Vec<u8>, raw_bytes: usize) {
        let len = frame.len();
        self.frames.push_back((frame, len, raw_bytes));
        self.total_bytes = self.total_bytes.saturating_add(len);
        self.total_raw_bytes = self.total_raw_bytes.saturating_add(raw_bytes as u64);
        self.evict();
    }

    /// Return a clone of all currently retained frames, in arrival order.
    /// Used by `serve_follower` to replay the backlog to a new follower.
    pub fn snapshot(&self) -> Vec<Vec<u8>> {
        self.frames.iter().map(|(f, _, _)| f.clone()).collect()
    }

    /// The recording-byte offset of the earliest PTY output byte still present
    /// in the backlog (Session-Sharing M14). Advertised to a freshly-attached
    /// follower as its pre-backlog seek floor. `0` until eviction begins.
    pub fn earliest_raw_offset(&self) -> u64 {
        self.earliest_raw_offset
    }

    /// Cumulative raw PTY output bytes ever appended — equals the recording's
    /// `global_byte_off` and the live tail's `anchor_byte` coordinate.
    pub fn total_raw_bytes(&self) -> u64 {
        self.total_raw_bytes
    }

    fn evict(&mut self) {
        while self.frames.len() > self.max_frames || self.total_bytes > self.max_bytes {
            if let Some((_, len, raw_bytes)) = self.frames.pop_front() {
                self.total_bytes = self.total_bytes.saturating_sub(len);
                self.earliest_raw_offset =
                    self.earliest_raw_offset.saturating_add(raw_bytes as u64);
            } else {
                break;
            }
        }
    }
}

/// Session socket for multi-follower PTY observation
struct SessionSocket {
    backlog: Arc<Mutex<SessionBacklog>>,
    tx: broadcast::Sender<Vec<u8>>,
    handle: Option<tokio::task::JoinHandle<()>>,
    followers: Arc<tokio::sync::Mutex<tokio::task::JoinSet<()>>>,
    follower_errors: Arc<Mutex<Option<String>>>,
    path: PathBuf,
    /// Set by [`Self::release_without_unlink`]: the path is left for the next
    /// runner of the session, whoever drops this.
    keep_path: bool,
}

impl SessionSocket {
    /// Create and start a new session socket server
    ///
    /// # Arguments
    /// * `path` - Path where the Unix domain socket will be created
    /// * `inject_tx` - Channel for receiving input injection from followers
    /// * `resize_tx` - Channel for receiving PTY resize events from followers
    /// * `max_frames` - Maximum frames to keep in backlog
    /// * `max_bytes` - Maximum bytes to keep in backlog
    /// * `send_timeout_ms` - Timeout for sending to slow followers
    /// * `(cols, rows)` - The agent's terminal size, for the screen model
    async fn start(
        path: &PathBuf,
        inject_tx: mpsc::UnboundedSender<Vec<u8>>,
        resize_tx: mpsc::UnboundedSender<(u16, u16)>,
        max_frames: usize,
        max_bytes: usize,
        send_timeout_ms: u64,
        (cols, rows): (u16, u16),
    ) -> Result<Self> {
        // A socket file nobody serves is a leftover and is replaced; one that
        // another live recorder serves is never taken over (or removed when
        // this one exits). A recorder nested inside another recording — the
        // command-trace shim's passthrough rewrite of an agent's command — is
        // handed the enclosing recorder's socket in `AH_CMDTRACE_SESSION_SOCKET`.
        if session_socket_is_served(path) {
            anyhow::bail!(
                "the session socket {} is served by another live recorder; refusing to take it over",
                path.display()
            );
        }
        if path.exists() {
            let _ = std::fs::remove_file(path);
        }

        // Ensure parent directory exists
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        // Bind the socket
        let mut listener = bind_session_socket(path)
            .with_context(|| format!("Failed to bind session socket at {}", path.display()))?;
        restrict_session_socket_permissions(path)
            .with_context(|| format!("Failed to secure session socket at {}", path.display()))?;

        info!(path = %path.display(), "Session socket started");

        let backlog = Arc::new(Mutex::new(SessionBacklog::with_screen(
            max_frames, max_bytes, cols, rows,
        )));
        let (tx, _) = broadcast::channel::<Vec<u8>>(1024);

        let backlog_clone = backlog.clone();
        let tx_main = tx.clone();
        let path_clone = path.clone();
        let followers = Arc::new(tokio::sync::Mutex::new(tokio::task::JoinSet::new()));
        let accept_followers = followers.clone();
        let follower_errors = Arc::new(Mutex::new(None));
        let accept_errors = follower_errors.clone();

        // Spawn the accept loop
        let handle = tokio::spawn(async move {
            info!("Session socket accept loop started");
            loop {
                match listener.accept_with_peer().await {
                    Ok((stream, peer)) => {
                        // Only a process the kernel attests runs outside every
                        // sandbox may follow or steer the session; any other
                        // connection is closed here, before a frame.
                        if let Err(refusal) = ah_core::recorder_control::authorize_following(&peer)
                        {
                            debug!(%refusal, "Closed a session socket connection that may not follow");
                            drop(stream);
                            continue;
                        }
                        debug!("New follower connected to session socket");
                        let tx_clone = tx_main.clone();
                        let backlog = backlog_clone.clone();
                        let inject_tx = inject_tx.clone();
                        let resize_tx = resize_tx.clone();

                        // The UDS acceptor pulls a `BoxedIpcStream` (a trait
                        // object that implements `AsyncRead + AsyncWrite +
                        // Unpin + Send`) and hands it straight to the
                        // transport-agnostic protocol driver. This is the
                        // M13e1 split: the acceptor owns the listen socket;
                        // the protocol logic lives in
                        // [`serve_follower_inner`] (also exposed publicly as
                        // [`serve_follower`] over a [`SessionHub`]) and is
                        // identical across UDS and (forthcoming) tunneled
                        // transports.
                        let mut followers = accept_followers.lock().await;
                        while let Some(result) = followers.try_join_next() {
                            if let Err(error) = result {
                                append_recording_error(
                                    &mut accept_errors
                                        .lock()
                                        .unwrap_or_else(|error| error.into_inner()),
                                    format!("Session follower failed: {error}"),
                                );
                            }
                        }
                        followers.spawn(serve_follower_inner(
                            stream,
                            tx_clone,
                            backlog,
                            inject_tx,
                            resize_tx,
                            send_timeout_ms,
                        ));
                    }
                    Err(e) => {
                        error!("Session socket accept error: {}", e);
                        break;
                    }
                }
            }
            let _ = std::fs::remove_file(path_clone);
            info!("Session socket accept loop terminated");
        });

        Ok(Self {
            backlog,
            tx,
            handle: Some(handle),
            followers,
            follower_errors,
            path: path.clone(),
            keep_path: false,
        })
    }

    /// Close the socket without confirming its retirement: the acceptor and
    /// every follower are stopped and joined, so each follower's connection
    /// is dropped and its client reads EOF now, not when the recorder value is
    /// dropped (a follower such as the headless control bridge ends with the
    /// session socket). Removing the path is best effort; task failures are
    /// logged rather than reported, because nothing confirms this retirement.
    async fn shutdown(&mut self) {
        if let Some(error) = self.stop_and_join_tasks().await {
            warn!(%error, "Session socket tasks failed while closing");
        }
        if !self.keep_path {
            let _ = std::fs::remove_file(&self.path);
        }
    }

    /// Hand the socket to the next runner of the session
    /// (`specs/Live-Upgrades.md` § Stop and resume, step 5): stop accepting,
    /// close the listener and every follower's connection, and leave the path
    /// where it is, so the new runner finds no live server there, replaces the
    /// stale file and binds it. Returns when the listener is closed.
    async fn release_without_unlink(&mut self) {
        self.keep_path = true;
        if let Some(handle) = self.handle.take() {
            handle.abort();
            // Aborting is only a request: the listener is closed once the task
            // has been dropped, which awaiting it waits for.
            let _ = handle.await;
        }
        let mut followers = self.followers.lock().await;
        followers.abort_all();
        while followers.join_next().await.is_some() {}
    }

    /// Join the acceptor and every owned follower after cancellation. Aborting
    /// a task alone does not establish that its socket/pipe has been dropped.
    async fn shutdown_and_wait(&mut self) -> Option<String> {
        let failure = self.stop_and_join_tasks().await;
        // Retain the path on a filesystem cleanup error. A caller may time out
        // without cancelling this worker or losing its cleanup capability.
        loop {
            match std::fs::remove_file(&self.path) {
                Ok(()) => break,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
                Err(error) => {
                    warn!(%error, path = %self.path.display(), "Session socket retirement remains pending");
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
        }
        failure
    }

    /// Abort the acceptor and the followers and wait until each task has
    /// finished, which drops its connection. Returns the tasks' failures.
    async fn stop_and_join_tasks(&mut self) -> Option<String> {
        let mut failure = None;
        if let Some(handle) = self.handle.take() {
            handle.abort();
            if let Err(error) = handle.await {
                if !error.is_cancelled() {
                    append_recording_error(
                        &mut failure,
                        format!("Session acceptor failed: {error}"),
                    );
                }
            }
        }
        let mut followers = self.followers.lock().await;
        followers.abort_all();
        while let Some(result) = followers.join_next().await {
            if let Err(error) = result {
                if !error.is_cancelled() {
                    append_recording_error(
                        &mut failure,
                        format!("Session follower failed: {error}"),
                    );
                }
            }
        }
        if let Some(error) =
            self.follower_errors.lock().unwrap_or_else(|error| error.into_inner()).take()
        {
            append_recording_error(&mut failure, error);
        }
        failure
    }

    /// Broadcast PTY data to all connected followers. The raw byte count is
    /// exactly what the recording appends as a `RecData`, so the backlog's
    /// offsets advance in lockstep with the recording (Session-Sharing M14).
    fn broadcast_data(&self, data: Vec<u8>) {
        publish_follower_frame(&self.backlog, &self.tx, &TaskManagerMessage::PtyData(data));
    }

    /// Broadcast PTY resize event to all connected followers
    fn broadcast_resize(&self, cols: u16, rows: u16) {
        publish_follower_frame(
            &self.backlog,
            &self.tx,
            &TaskManagerMessage::PtyResize((cols, rows)),
        );
    }

    /// Broadcast PTY exit event to all connected followers.
    /// This notifies followers that the command has completed so they can exit
    /// immediately rather than waiting for the socket to close (which may be
    /// delayed by the grace period).
    fn broadcast_exit(&self, exit_code: Option<u32>) {
        // Use u32::MAX to represent unknown/missing exit code
        let code = exit_code.unwrap_or(u32::MAX);
        publish_follower_frame(&self.backlog, &self.tx, &TaskManagerMessage::PtyExit(code));
    }
}

impl Drop for SessionSocket {
    // Drop cannot wait: it aborts the acceptor, and dropping the followers'
    // JoinSet with the value aborts them.
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            handle.abort();
        }
        if !self.keep_path {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Whether another process is serving a session socket at `path` right now:
/// a connection to it is accepted. A recorder never binds over, or removes, a
/// socket that is served (`specs/ah-agent-record.md`, session sockets), so a
/// nested recording cannot take its enclosing recorder's followers away.
#[cfg(unix)]
pub fn session_socket_is_served(path: &std::path::Path) -> bool {
    std::os::unix::net::UnixStream::connect(path).is_ok()
}

/// Named pipes (Windows) cannot be bound twice, so a served pipe already
/// refuses a second listener; nothing needs probing.
#[cfg(not(unix))]
pub fn session_socket_is_served(_path: &std::path::Path) -> bool {
    false
}

/// Bind the session socket owner-only (`0600`) from the moment it is
/// reachable at `path`. Its parent may be shared, so a bind there followed by
/// a `chmod` would leave a window in which another local user could connect;
/// [`IpcListener::bind_owner_only`] closes it without narrowing the
/// process-wide umask, which would also narrow every directory another thread
/// creates meanwhile.
fn bind_session_socket(path: &std::path::Path) -> Result<IpcListener> {
    Ok(IpcListener::bind_owner_only(path)?)
}

#[cfg(unix)]
fn restrict_session_socket_permissions(path: &std::path::Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
}

#[cfg(not(unix))]
fn restrict_session_socket_permissions(_path: &std::path::Path) -> std::io::Result<()> {
    Ok(())
}

/// Shared per-session state accessed by every connected follower.
///
/// A [`SessionHub`] couples the broadcast fan-out (PTY → followers), the
/// rolling backlog cache (for late joiners), the input/resize back-channels
/// to the recorder's main loop, and a per-follower send timeout. It is
/// constructed once when the session socket starts and shared via `Arc`.
///
/// Decoupling the hub from the listen socket is the M13e1 split: the same
/// hub backs UDS followers today and will back tunneled followers in M13e2.
pub struct SessionHub {
    /// Live PTY frame broadcast; each follower's writer task subscribes here.
    pub tx: broadcast::Sender<Vec<u8>>,
    /// Rolling backlog of already-framed bytes for backlog replay on connect.
    pub backlog: Arc<Mutex<SessionBacklog>>,
    /// Channel to the recorder's main loop carrying follower-injected input.
    pub inject_tx: mpsc::UnboundedSender<Vec<u8>>,
    /// Channel to the recorder's main loop carrying follower-driven resize
    /// requests; the recorder forwards these to the PTY master.
    pub resize_tx: mpsc::UnboundedSender<(u16, u16)>,
    /// Per-follower write timeout in milliseconds; followers that block for
    /// longer than this are evicted to keep one slow client from stalling
    /// the broadcast.
    pub send_timeout_ms: u64,
}

/// What a follower is sent first, and the live subscription that continues it.
///
/// Both halves are taken under one hold of the backlog lock, and every
/// publisher ([`publish_follower_frame`]) holds that same lock across its push
/// and its send. So each frame reaches the follower exactly once: in the first
/// part, or through the subscription, never in both and never in neither.
pub type FollowerStart = (Vec<Vec<u8>>, broadcast::Receiver<Vec<u8>>);

/// Subscribe a follower that is painted from the retained frames: the floor
/// (Session-Sharing M14, the recording offset of the first retained byte),
/// then the backlog as it stands. `None` when the backlog lock is poisoned.
pub fn subscribe_retained(
    backlog: &Mutex<SessionBacklog>,
    tx: &broadcast::Sender<Vec<u8>>,
) -> Option<FollowerStart> {
    let bg = backlog.lock().ok()?;
    let floor = ServerToFollower::BacklogFloor {
        recording_byte_offset: bg.earliest_raw_offset(),
    }
    .to_length_prefixed_bytes();
    let frames = std::iter::once(floor).chain(bg.snapshot()).collect();
    Some((frames, tx.subscribe()))
}

/// Subscribe a follower that is painted from the terminal model (the viewer's
/// `RequestScreenBacklog`): the floor at the offset the snapshot stands at, the
/// agent's size, then one `PtyData` that repaints the screen, cursor and modes
/// included (`specs/Live-Upgrades-M3-Snapshot-Attach-Design.md`). The snapshot
/// starts with a terminal reset, so it repaints over anything drawn before it.
/// `None` when the backlog lock is poisoned.
pub fn subscribe_screen(
    backlog: &Mutex<SessionBacklog>,
    tx: &broadcast::Sender<Vec<u8>>,
) -> Option<FollowerStart> {
    let bg = backlog.lock().ok()?;
    Some((screen_frames(&bg), tx.subscribe()))
}

/// [`subscribe_screen`] for a follower that already holds a subscription and
/// has fallen behind it (`Lagged`): a fresh snapshot and a receiver at the live
/// tail, taken under the backlog lock, repaint it without a gap. A writer
/// holds only its receiver, never the sender, so the channel still closes when
/// the session ends. `None` when the backlog lock is poisoned.
pub fn resubscribe_screen(
    backlog: &Mutex<SessionBacklog>,
    rx: &broadcast::Receiver<Vec<u8>>,
) -> Option<FollowerStart> {
    let bg = backlog.lock().ok()?;
    Some((screen_frames(&bg), rx.resubscribe()))
}

/// The frames [`subscribe_screen`] sends, built under the caller's lock.
fn screen_frames(bg: &SessionBacklog) -> Vec<Vec<u8>> {
    let snapshot = bg.screen_snapshot();
    let (cols, rows) = snapshot.size;
    vec![
        ServerToFollower::BacklogFloor {
            recording_byte_offset: snapshot.raw_offset,
        }
        .to_length_prefixed_bytes(),
        ServerToFollower::Resize { cols, rows }.to_length_prefixed_bytes(),
        ServerToFollower::PtyData(snapshot.bytes).to_length_prefixed_bytes(),
    ]
}

/// Publish one frame to a session's followers: into the terminal model (PTY
/// output and resizes), into the retained frames, and onto the live broadcast,
/// all under one hold of the backlog lock (see [`FollowerStart`]).
///
/// Only `PtyData` carries raw PTY bytes in the recording's offset coordinate;
/// every other frame is a control frame and advances no offset.
pub fn publish_follower_frame(
    backlog: &Mutex<SessionBacklog>,
    tx: &broadcast::Sender<Vec<u8>>,
    msg: &TaskManagerMessage,
) {
    let framed = msg.to_length_prefixed_bytes();
    let raw_bytes = match msg {
        TaskManagerMessage::PtyData(bytes) => bytes.len(),
        _ => 0,
    };
    match backlog.lock() {
        Ok(mut bg) => {
            match msg {
                TaskManagerMessage::PtyData(bytes) => bg.record_output(bytes),
                TaskManagerMessage::PtyResize((cols, rows)) => bg.record_resize(*cols, *rows),
                _ => {}
            }
            bg.push(framed.clone(), raw_bytes);
            if tx.send(framed).is_err() {
                // No follower yet: the frame waits in the backlog.
                trace!("No active followers; frame kept in the backlog");
            }
        }
        Err(_) => {
            // A poisoned replay cache must not take down the live followers.
            warn!("Session backlog mutex poisoned; broadcasting without a backlog");
            let _ = tx.send(framed);
        }
    }
}

/// Drive the session-socket protocol against a single connected follower
/// stream.
///
/// This is the **server side** of the M13e1 protocol/transport split. It is
/// transport-agnostic: any `AsyncRead + AsyncWrite + Unpin + Send + 'static`
/// stream works (Unix domain socket, `tokio::io::duplex` pair, future QUIC
/// tunnel — see M13e2). The UDS acceptor in [`SessionSocket::start`] hands
/// off a `BoxedIpcStream` here; tests in `ah-passthrough-protocol` and the
/// `acp_*_follow.rs` integration suite exercise it under both real and
/// in-memory transports.
///
/// On entry the function:
///
/// 1. Snapshots and replays the per-session backlog as a sequence of
///    already-framed bytes (preserving exact pre-refactor byte order on the
///    wire — the backlog stores length-prefixed
///    [`ah_passthrough_protocol::ServerToFollower`] encodings).
/// 2. Drives an owned writer future that drains the live broadcast channel onto the
///    follower; slow followers are dropped on send timeout or `Lagged` recv.
/// 3. Reads frames from the follower in the current task, dispatching
///    `Keystrokes` to `hub.inject_tx` and `Resize` to `hub.resize_tx` (and
///    rebroadcasting the resize to peers + backlog so late joiners learn
///    the latest geometry).
/// 4. On the follower's `RequestScreenBacklog` (a viewer's first frame),
///    swaps the writer onto a fresh subscription taken with the screen
///    snapshot ([`subscribe_screen`]), so a late viewer is painted from the
///    terminal model even after the frames that set its modes were evicted.
///
/// The reader returning EOF does **not** abort the writer future — the follower
/// may be read-only (e.g. a piped consumer) and the broadcast continues until
/// the session ends or the write side breaks.
pub async fn serve_follower<S>(stream: S, hub: Arc<SessionHub>)
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    serve_follower_inner(
        stream,
        hub.tx.clone(),
        hub.backlog.clone(),
        hub.inject_tx.clone(),
        hub.resize_tx.clone(),
        hub.send_timeout_ms,
    )
    .await
}

/// Why a session-socket frame was not applied when the recording no longer
/// takes input (it is ending).
const SESSION_LOOP_GONE: &str = "the recording session is no longer taking input";

/// Write one frame to a follower and flush it. `false` when the follower is
/// gone, or did not take the frame within `send_timeout` when one is given.
async fn write_follower_frame<W>(
    writer: &mut W,
    frame: &[u8],
    send_timeout: Option<Duration>,
) -> bool
where
    W: AsyncWrite + Unpin,
{
    let written = match send_timeout {
        Some(limit) => match tokio::time::timeout(limit, writer.write_all(frame)).await {
            Ok(result) => result,
            Err(_) => {
                debug!("Follower send timeout, evicting slow follower");
                return false;
            }
        },
        None => writer.write_all(frame).await,
    };
    if let Err(e) = written {
        debug!("Follower write error: {}", e);
        return false;
    }

    if let Err(e) = writer.flush().await {
        debug!("Follower flush failed: {}", e);
        return false;
    }

    true
}

/// Internal entry point used both by [`serve_follower`] (public typed API)
/// and by the UDS acceptor loop (which already has the individual handles
/// available, so it skips constructing a [`SessionHub`]).
async fn serve_follower_inner<S>(
    stream: S,
    tx: broadcast::Sender<Vec<u8>>,
    backlog: Arc<Mutex<SessionBacklog>>,
    inject_tx: mpsc::UnboundedSender<Vec<u8>>,
    resize_tx: mpsc::UnboundedSender<(u16, u16)>,
    send_timeout_ms: u64,
) where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    debug!("New follower connected to session socket");
    let (mut reader, mut writer) = tokio::io::split(stream);

    // Subscribe to live frames *and* snapshot the backlog under a single
    // backlog-lock hold. Broadcasters (`broadcast_data` / `broadcast_resize`
    // / `broadcast_exit` and the resize rebroadcast below) also hold this
    // same lock across both their `bg.push` and the `tx.send`. That mutual
    // exclusion is what guarantees every frame is delivered exactly once to
    // each follower: any frame committed to the backlog before our snapshot
    // is in `frames`; any frame committed after our snapshot is sent to
    // `tx` while we hold the lock, so the subscription created here is
    // already registered and will receive it. Releasing the lock between
    // subscribe and snapshot (or between push and send on the broadcaster
    // side) re-opens the race where a frame is added to the backlog after
    // our snapshot but its `tx.send` runs before our subscribe — losing it
    // to late-joining followers. Backlog frames are stored as
    // already-length-prefixed `TaskManagerMessage` bytes, which is exactly
    // the [`ServerToFollower`] wire encoding, so we can write them as-is
    // without re-encoding.
    let Some((retained, mut rx)) = subscribe_retained(&backlog, &tx) else {
        warn!("Session backlog mutex poisoned; dropping follower");
        return;
    };

    let (direct_tx, mut direct_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    // A screen request swaps the writer onto a fresh subscription and sends the
    // screen snapshot taken with it (see the reader loop below).
    let (swap_tx, mut swap_rx) = mpsc::unbounded_channel::<FollowerStart>();
    debug!("Follower subscribed to broadcast channel");
    // Keep both halves inside this future: dropping/joining the owning
    // follower must close its stream, including after a reader panic. A
    // detached writer task otherwise survives SessionSocket's retirement.
    let writer_backlog = backlog.clone();
    let writer_future = async move {
        debug!("Follower writer task started");
        // The retained frames are replayed here, with the reader already
        // running, so a viewer's screen request is seen during the replay: the
        // rest of the replay is then skipped, since the snapshot repaints it.
        debug!("Sending {} backlog frames to new follower", retained.len());
        let mut pending = None;
        for frame in retained {
            if let Ok(swap) = swap_rx.try_recv() {
                pending = Some(swap);
                break;
            }
            // A command-only client waits for its acknowledgement, not for
            // the backlog: it goes out between whole frames, at once.
            while let Ok(direct) = direct_rx.try_recv() {
                if writer.write_all(&direct).await.is_err() {
                    return;
                }
            }
            if writer.write_all(&frame).await.is_err() {
                warn!("Failed to send backlog frame to follower, disconnecting");
                return;
            }
        }
        debug!("Backlog replay to follower done");
        // A follower that cannot take a write within the timeout is dropped, and
        // so is one that falls behind the broadcast (Lagged), unless it is
        // painted from the screen: it is never timed out (a timeout mid-frame
        // would leave it waiting for the rest of a frame), and a lag repaints
        // it from a fresh snapshot.
        let send_timeout = Duration::from_millis(send_timeout_ms);
        let mut screen = false;
        loop {
            let timeout = (!screen).then_some(send_timeout);
            // A queued screen snapshot is handled before the subscription it
            // replaces, so a lag on the old one cannot pre-empt it.
            let (snapshot, new_rx) = if let Some(swap) = pending.take() {
                swap
            } else {
                tokio::select! {
                    biased;
                    Some(frame) = direct_rx.recv() => {
                        if !write_follower_frame(&mut writer, &frame, timeout).await {
                            break;
                        }
                        continue;
                    }
                    Some(swap) = swap_rx.recv() => swap,
                    result = rx.recv() => match result {
                        Ok(frame) => {
                            if !write_follower_frame(&mut writer, &frame, timeout).await {
                                break;
                            }
                            continue;
                        }
                        Err(broadcast::error::RecvError::Lagged(n)) if screen => {
                            debug!(n, "Screen follower lagged; repainting it from the model");
                            let Some(swap) = resubscribe_screen(&writer_backlog, &rx) else {
                                warn!("Session backlog mutex poisoned; evicting lagged follower");
                                break;
                            };
                            swap
                        }
                        Err(broadcast::error::RecvError::Lagged(n)) => {
                            warn!("Follower lagged by {} messages, evicting", n);
                            break;
                        }
                        Err(_) => {
                            debug!("Follower broadcast channel closed");
                            break;
                        }
                    },
                }
            };
            // The snapshot was taken with `new_rx`, so the frames the old
            // subscription still holds are already in it and are dropped.
            rx = new_rx;
            screen = true;
            let mut written = true;
            for frame in snapshot {
                if !write_follower_frame(&mut writer, &frame, None).await {
                    written = false;
                    break;
                }
            }
            if !written {
                break;
            }
        }
        debug!("Follower writer task terminated");
    };
    tokio::pin!(writer_future);

    // Read injected input / resize instructions from follower (run concurrently with writer).
    // Using the typed [`FollowerToServer`] reader keeps framing identical
    // to the pre-refactor `TaskManagerMessage::read_from` path.
    let reader_future = async move {
        // Why a frame since the last acknowledgement request was not applied,
        // if one was not (`ah_core::session_control`).
        let mut not_applied: Option<String> = None;
        loop {
            match FollowerToServer::read_from(&mut reader).await {
                Ok(FollowerToServer::Keystrokes(bytes)) => {
                    debug!(
                        "Received {} bytes of injected input from follower",
                        bytes.len()
                    );
                    if inject_tx.send(bytes).is_err() {
                        not_applied.get_or_insert_with(|| SESSION_LOOP_GONE.to_string());
                    }
                }
                Ok(FollowerToServer::Resize { cols, rows }) => {
                    if let Err(error) = crate::validate_terminal_dimensions(cols, rows) {
                        warn!(%error, "Ignoring invalid resize from follower");
                        not_applied.get_or_insert_with(|| {
                            format!("invalid PTY resize {cols}x{rows}: {error}")
                        });
                        continue;
                    }
                    debug!("Received resize from follower: {}x{}", cols, rows);
                    // Rebroadcast to peers and the backlog so late joiners learn
                    // the latest geometry; the frame is byte-identical to
                    // `ServerToFollower::Resize`.
                    publish_follower_frame(
                        &backlog,
                        &tx,
                        &TaskManagerMessage::PtyResize((cols, rows)),
                    );
                    if resize_tx.send((cols, rows)).is_err() {
                        not_applied.get_or_insert_with(|| SESSION_LOOP_GONE.to_string());
                    }
                }
                Ok(FollowerToServer::Ping(id)) => {
                    debug!(id, "Received passthrough latency ping from follower");
                    let frame = ServerToFollower::Pong(id).to_length_prefixed_bytes();
                    let _ = direct_tx.send(frame);
                }
                Ok(FollowerToServer::RequestScreenBacklog) => {
                    // Take the snapshot and the subscription under one lock, so the
                    // live frames that follow start exactly where the snapshot stops.
                    let Some(swap) = subscribe_screen(&backlog, &tx) else {
                        warn!("Session backlog mutex poisoned; ignoring screen request");
                        continue;
                    };
                    if swap_tx.send(swap).is_err() {
                        debug!("Follower writer has gone; screen request dropped");
                        break;
                    }
                }
                Ok(FollowerToServer::Other(message)) => match *message {
                    TaskManagerMessage::SessionControlAckRequest(id) => {
                        // This socket attests no peer, so a connection is
                        // never refused here; the frames before the request
                        // were handled in order above.
                        let answer = match not_applied.take() {
                            Some(reason) => SessionControlAckPayload::new(
                                id,
                                SESSION_CONTROL_NOT_APPLIED,
                                &reason,
                            ),
                            None => SessionControlAckPayload::new(id, SESSION_CONTROL_APPLIED, ""),
                        };
                        let frame = TaskManagerMessage::SessionControlAck(answer)
                            .to_length_prefixed_bytes();
                        let _ = direct_tx.send(frame);
                    }
                    TaskManagerMessage::Signal(_) => {
                        not_applied.get_or_insert_with(|| {
                            "a passthrough recording takes no signals over its session socket"
                                .to_string()
                        });
                    }
                    TaskManagerMessage::DeliverQuestionAnswer(_)
                    | TaskManagerMessage::DeliverManagerQuestionAnswer(_) => {
                        not_applied.get_or_insert_with(|| {
                            "a passthrough recording takes no question answers over its session socket"
                                .to_string()
                        });
                    }
                    // Ignore other message types from follower (matches
                    // pre-refactor behavior — frames the recorder isn't expecting
                    // are discarded but the framing stays aligned).
                    _ => {}
                },
                Err(_) => {
                    debug!("Follower input closed; owned output future remains active");
                    // Don't abort the writer! The follower might just be read-only.
                    // The writer terminates when the broadcast channel closes or the
                    // write side breaks.
                    break;
                }
            }
        }
    };
    tokio::select! {
        _ = &mut writer_future => {},
        _ = reader_future => writer_future.await,
    }
}

/// Exit status of the recorded command
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExitStatus {
    pub code: Option<u32>,
    /// Whether the command died by a signal rather than exiting
    /// ([`PtyEvent::Exit`]); `false` when that is not known.
    pub signaled: bool,
}

impl ExitStatus {
    pub fn success(&self) -> bool {
        self.code == Some(0)
    }
}

/// Statistics tracked during command recording.
///
/// These stats are accumulated as the command runs and are available
/// after the recorder completes.
#[derive(Debug, Clone, Default)]
pub struct RecordingStats {
    /// Total bytes of PTY output (combined stdout/stderr since PTY merges them)
    pub total_output_bytes: usize,
    /// Total number of newlines seen in the output
    pub total_lines: usize,
}

impl RecordingStats {
    /// Create new empty recording stats
    pub fn new() -> Self {
        Self::default()
    }

    /// Update stats with new data chunk
    pub fn process_data(&mut self, data: &[u8]) {
        self.total_output_bytes += data.len();
        // Count newlines in the data
        self.total_lines += data.iter().filter(|&&b| b == b'\n').count();
    }
}

/// Result of running the passthrough recorder.
///
/// Contains both the exit status and recording statistics.
#[derive(Debug, Clone)]
pub struct RecordingResult {
    /// Exit status of the command
    pub exit_status: ExitStatus,
    /// Statistics accumulated during recording
    pub stats: RecordingStats,
    /// Independent physical-resource evidence, not inferred from an exit code.
    pub retirement: RecordingRetirement,
    /// Recording failure reported separately after physical cleanup. A joined
    /// failed reader cannot hold a retired command alive as a phantom obligation.
    pub recording_error: Option<String>,
    /// The agent ended as the hand-over of an upgrade ([`crate::handover`]):
    /// no follower was told the session ended, the recording is closed and the
    /// session socket was released without being removed.
    pub handed_over: bool,
}

/// How long a recorder waits, after a remote `PtyExit`, for the
/// [`TaskManagerMessage::PtyExitSignal`] the remote-session daemon sends
/// right after it. A daemon that predates the frame closes the channel
/// instead, which ends the wait at once; the bound only matters for a
/// channel that neither sends the frame nor closes.
const REMOTE_EXIT_SIGNAL_WAIT: Duration = Duration::from_secs(1);

/// Whether the remote child whose `PtyExit` was just read died by a signal:
/// the next frame on the command-exec channel, when it is a
/// [`TaskManagerMessage::PtyExitSignal`] of a version this build knows
/// (`specs/Session-Activity-States.md` § How an execution ends, decision 4).
/// Anything else (the channel closing, as a daemon that predates the frame
/// does; another frame; nothing within [`REMOTE_EXIT_SIGNAL_WAIT`]) means
/// no signal is known, which reads the exit by its code alone, as before
/// the frame existed.
pub(crate) async fn read_remote_exit_signal<R>(reader: &mut R) -> bool
where
    R: tokio::io::AsyncReadExt + Unpin,
{
    match tokio::time::timeout(
        REMOTE_EXIT_SIGNAL_WAIT,
        TaskManagerMessage::read_from(reader),
    )
    .await
    {
        Ok(Ok(TaskManagerMessage::PtyExitSignal(payload))) => payload.signaled().unwrap_or(false),
        Ok(Ok(other)) => {
            trace!(?other, "no PtyExitSignal after the remote PtyExit");
            false
        }
        Ok(Err(_)) | Err(_) => false,
    }
}

/// Diagnostics survive successful physical retirement, but cannot themselves
/// create a never-finishable cleanup obligation for already-joined resources.
fn append_recording_error(errors: &mut Option<String>, error: String) {
    match errors {
        Some(errors) => {
            errors.push_str("; ");
            errors.push_str(&error);
        }
        None => *errors = Some(error),
    }
}

/// Evidence available when a recorder finishes. Legacy remote command-exec
/// acknowledges root exit before descendant cleanup; it cannot prove retirement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordingRetirement {
    /// Ordinary recorder finalization was not asked to prove owned cleanup.
    NotRequested,
    /// No command was allocated, or a failed launch's exact owned capabilities
    /// were retired. This does not turn the failed launch into a successful one.
    NoCommandRemaining,
    /// Root exit, capture join, and local follower cleanup completed. The scope
    /// records the *qualified* descendant evidence; none of these values alone
    /// discharges a durable supervisor assignment or proves crash-safe allocation.
    LocalCommandRetired {
        descendant_scope: LocalDescendantScope,
    },
    /// Remote root exit is separate from remote tree/assignment retirement.
    RemoteUnconfirmed { command_exit_observed: bool },
}

/// Scope of local descendant cleanup, distinct from whole-session containment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalDescendantScope {
    /// Private Windows Job was empty and retained member handles signaled.
    /// Spawn-before-assignment is not yet atomic against owner process crashes.
    JobContained,
    /// All identity-pinned, discovered Unix members were retired. Discovery is
    /// best effort: this is NOT escape-proof containment or full-tree evidence.
    TrackedOwnedMembers,
    /// The backend never obtained a descendant tracker. Root exit is useful
    /// evidence, but this cannot silently satisfy a command cleanup contract.
    TrackerUnavailable,
}

impl RecordingRetirement {
    /// Whether the qualified local ACP command cleanup contract was met.
    /// This deliberately is not a supervisor-obligation discharge predicate.
    pub fn permits_command_release(self) -> bool {
        matches!(
            self,
            Self::NoCommandRemaining
                | Self::LocalCommandRetired {
                    descendant_scope: LocalDescendantScope::JobContained
                        | LocalDescendantScope::TrackedOwnedMembers,
                }
        )
    }
}

/// The PTY source for the passthrough recorder.
///
/// This determines whether the recorder spawns its own command or uses
/// an externally-provided PTY master.
#[allow(clippy::large_enum_variant)] // RecordingSession is always stack-allocated; Box would add indirection without benefit since PtySource lives on the heap in PassthroughRecorder
enum PtySource {
    /// Recorder spawned the command and owns the recording session
    Spawned(RecordingSession),
    /// External PTY master provided by the caller (Unix only, uses nix::pty)
    #[cfg(unix)]
    External {
        reader: PtyMasterReader,
        writer: Arc<tokio::sync::Mutex<PtyMasterWriter>>,
    },
    /// The command runs on a remote daemon's command-exec service; the
    /// recorder consumes the `PtyEvent` stream forwarded over the network
    /// (SSH-Remote-Sessions M3, §4.5). The `session` is fed by a background
    /// task that decodes `TaskManagerMessage` frames off the remote stream;
    /// `remote_writer` carries follower input / resize / signals back to the
    /// remote PTY.
    Remote {
        session: RecordingSession,
        remote_writer: Arc<tokio::sync::Mutex<Box<dyn AsyncWrite + Unpin + Send>>>,
        reader_task: tokio::task::JoinHandle<()>,
    },
}

/// A no-op [`portable_pty::ChildKiller`] for the remote PTY source.
///
/// The remote daemon owns the real child process; the local recorder has
/// nothing to kill locally. Killing the recording instead happens by sending a
/// `Signal` over the command-exec channel (see [`PassthroughRecorder::run_remote_pty`]).
#[derive(Debug)]
struct NoopChildKiller;

impl portable_pty::ChildKiller for NoopChildKiller {
    fn kill(&mut self) -> std::io::Result<()> {
        Ok(())
    }

    fn clone_killer(&self) -> Box<dyn portable_pty::ChildKiller + Send + Sync> {
        Box::new(NoopChildKiller)
    }
}

/// Session-Sharing M16: a terminal snapshot-moment injected into the recorder
/// from outside the PTY event loop (the in-VM `AgentHarborFsSnapshotTrigger`).
///
/// When an AgentHarborFS filesystem snapshot is captured, the trigger sends one of
/// these so the recorder writes a correlated terminal `RecSnapshot` into the
/// MAIN recording (`events.ahr`) at the current PTY byte anchor. The `label`
/// carries the AgentHarborFS snapshot id encoded via
/// `ah_rest_api_contract::encode_fs_snapshot_moment_label`, so the M13
/// moment-index renderer can decode the correlation back out. Keeping this type
/// contract-agnostic (a plain label string) avoids a dependency edge from the
/// recorder onto the label convention.
#[derive(Debug, Clone)]
pub struct RecorderSnapshotMoment {
    /// The terminal moment label (carries the encoded AgentHarborFS snapshot id).
    pub label: String,
    /// Snapshot timestamp in nanoseconds since the UNIX epoch. `None` lets the
    /// recorder stamp it at write time.
    pub ts_ns: Option<u64>,
}

/// FM1 (passthrough): a native session-file event, already lowered by the
/// caller into the exact arguments [`RecordingSession::feed_session_event`]
/// expects, ready to route into the recorder's own [`EventFusionBuffer`].
///
/// The lowering (watcher [`SessionFileEvent`] → contract `SessionEvent` →
/// serialized payload + fusion routing metadata) lives in the caller
/// (`ah-tui`'s `record.rs`, which already depends on `ah-agents` and the
/// contract crate). Keeping the wire type here a plain, contract-agnostic
/// tuple-of-fields avoids an `ah-recorder → ah-agents` dependency cycle while
/// still funnelling every event through the SINGLE fusion buffer the recorder
/// already enables in [`PassthroughRecorder::start`] — no duplicated fusion
/// logic.
///
/// See `crates/ah-tui/src/record.rs::fusion_feed_from_session_file_event` for
/// the producer and `specs/AHR-Event-Fusion.md` for the pipeline.
#[derive(Debug, Clone)]
pub struct SessionEventFeed {
    /// Correlation id (tool_use_id) for snapshot fusion, when applicable.
    pub tool_use_id: Option<String>,
    /// Event-kind tag (`EVENT_TAG_TOOL_EXECUTION` / `_AGENT_MESSAGE` / …).
    pub event_kind_tag: u8,
    /// Serialized contract `SessionEvent` payload written as the
    /// `RecAgentEvent` body once fusion emits it.
    pub payload: Vec<u8>,
    /// Whether this event should buffer awaiting a correlated filesystem
    /// snapshot (`true` for `ToolUse`; `false` for message/thought/result,
    /// which flush immediately).
    pub expects_snapshot: bool,
}

/// Passthrough recorder for PTY command execution with session socket support
/// The recorder's view of its session socket for the runner's upgrade driver:
/// the screen it models, and a way to tell the connected followers something.
/// Cheap to clone and `Send`, unlike the recorder.
#[derive(Clone)]
pub struct FollowerFeed {
    backlog: Arc<Mutex<SessionBacklog>>,
    tx: broadcast::Sender<Vec<u8>>,
}

impl FollowerFeed {
    /// The text of the screen the agent has drawn so far, without formatting
    /// (the activity record reads the idle prompt from it).
    pub fn screen_text(&self) -> String {
        self.backlog.lock().map(|backlog| backlog.screen_text()).unwrap_or_default()
    }

    /// [`Self::screen_text`] with the dim-blanked text beside it, from one look
    /// at the screen (the draft reader needs both, Live-Upgrades.md § Safe
    /// checkpoint, "Capture").
    pub fn screen_texts(&self) -> ScreenText {
        self.backlog.lock().map(|backlog| backlog.screen_texts()).unwrap_or_default()
    }

    /// Send `message` to the followers connected now. It is **not** kept in the
    /// backlog: a follower that attaches later is painted from the screen, and
    /// a fence replayed to it after a rollback would be a lie. Returns how many
    /// followers it reached.
    pub fn broadcast(&self, message: &TaskManagerMessage) -> usize {
        self.tx.send(message.to_length_prefixed_bytes()).unwrap_or(0)
    }
}

pub struct PassthroughRecorder {
    #[allow(dead_code)]
    config: PassthroughRecorderConfig,
    session_socket: Option<SessionSocket>,
    pty_source: Option<PtySource>,
    inject_rx: mpsc::UnboundedReceiver<Vec<u8>>,
    /// The sending end of `inject_rx`, for [`Self::input_sender`].
    inject_tx: mpsc::UnboundedSender<Vec<u8>>,
    resize_rx: mpsc::UnboundedReceiver<(u16, u16)>,
    /// FM1 (passthrough): externally-fed native session-file events, routed into
    /// the spawned session's [`EventFusionBuffer`] by [`Self::run_spawned`].
    /// `None` until a caller installs a sender via
    /// [`Self::session_event_feed_sender`] before [`Self::run`]; the headless
    /// launcher installs it when the per-agent session watcher is active.
    session_event_rx: Option<mpsc::Receiver<SessionEventFeed>>,
    /// Optional shutdown signal for the producer feeding `session_event_rx`.
    /// When installed, the spawned recorder sets it as soon as the child exits
    /// and waits for the producer to close the feed before finalizing the AHR.
    session_event_source_stop: Option<Arc<AtomicBool>>,
    /// Notified when `session_event_source_stop` is set.
    session_event_source_stop_notice: Option<Arc<tokio::sync::Notify>>,
    /// Session-Sharing M16: externally-injected terminal snapshot-moments
    /// (in-VM AgentHarborFS-snapshot correlation). `None` until a caller installs a
    /// receiver via [`PassthroughRecorder::set_snapshot_receiver`] before
    /// [`PassthroughRecorder::run`]; the host/leader recorder leaves it unset so
    /// its existing snapshot behavior is unchanged.
    snapshot_rx: Option<mpsc::UnboundedReceiver<RecorderSnapshotMoment>>,
    running: Arc<AtomicBool>,
    shutdown_notify: Arc<Notify>,
    /// The pid of the command this recorder spawned (Unix PTY backend);
    /// `None` for an external PTY, a remote command or the Windows piped
    /// backend.
    child_pid: Option<u32>,
}

impl PassthroughRecorder {
    /// Start a new passthrough recorder
    ///
    /// This creates the session socket (if configured), spawns the PTY process,
    /// and sets up the recording infrastructure. The caller must then call `run()`
    /// to begin the event loop.
    pub async fn start(config: PassthroughRecorderConfig) -> Result<Self> {
        // Validate before creating a socket/file or spawning the child. This is
        // the public library boundary for both the PTY and Windows piped paths.
        crate::validate_terminal_dimensions(config.pty_cols, config.pty_rows)?;
        // No session starts under a third-party grant in this release
        // (`ah_config_types::third_party_launch`), checked before anything of
        // the child exists.
        ah_config_types::third_party_launch::admit_grant_from_env()?;

        // M13 — the structural half of "no code path spawns an agent with
        // the service token".
        //
        // Every agent process the enrollment daemon creates is born here:
        // `spawn_pty_backend` on Unix and `spawn_piped_backend` on Windows
        // are the only two backends, and both are reached only through this
        // function. The guard asks the *operating system* which account the
        // spawning process is holding rather than trusting the call site, so
        // a caller added tomorrow that forgets to resolve an identity gets a
        // hard refusal instead of a silently-SYSTEM agent.
        //
        // It is a no-op for every non-service caller — a developer's
        // `ah task`, CI, and the entire Unix path — because
        // `service_account_kind()` reports `NotAService` there.
        guard_agent_spawn(&config.spawn_identity, &config.command)
            .map_err(|err| anyhow::anyhow!("{err}"))?;

        let diagnostic_args = redact_cli_args_for_diagnostics(&config.args);
        info!(
            command = %config.command,
            args = ?diagnostic_args,
            spawn_identity = %config
                .spawn_identity
                .resolved()
                .map(|identity| format!("{}({})", identity.user(), identity.source().tag()))
                .unwrap_or_else(|| "inherit-caller-token".to_string()),
            "Starting passthrough recorder"
        );

        // Channels for follower-driven input injection and resize events
        let (inject_tx, inject_rx) = mpsc::unbounded_channel::<Vec<u8>>();
        let (resize_tx, resize_rx) = mpsc::unbounded_channel::<(u16, u16)>();

        // Set up session socket if configured
        let session_socket = if let Some(ref socket_path) = config.session_socket_path {
            Some(
                SessionSocket::start(
                    socket_path,
                    inject_tx.clone(),
                    resize_tx.clone(),
                    config.session_socket_max_frames,
                    config.session_socket_max_bytes,
                    config.follower_send_timeout_ms,
                    (config.pty_cols, config.pty_rows),
                )
                .await?,
            )
        } else {
            None
        };

        // Create AHR writer (only if output file is specified)
        let writer = if let Some(ref path) = config.out_file {
            let writer_config = WriterConfig::default().with_brotli_quality(config.brotli_q);
            Some(
                AhrWriter::create_or_append(path, writer_config, config.append_recording)
                    .context("Failed to open the AHR writer")?,
            )
        } else {
            None
        };

        // Spawn the child and obtain the PtyEvent stream. On Unix we use the
        // portable-pty PTY backend (full terminal emulation); on Windows we use
        // a piped-stdio backend because portable-pty's ConPTY backend does not
        // execute headless children reliably (the child is created but never
        // actually runs — see `specs/Windows-E2E-Test-Remaining-Work.md`
        // and the diagnostic logged in commit 37fee4f6a). The piped backend
        // captures stdout/stderr byte-by-byte and feeds the same `PtyEvent`
        // channel that the Unix path uses, so the rest of the recorder
        // (RecordingSession, broadcast, .ahr writer, follower socket) is
        // identical across platforms. Limitations vs PTY: no terminal resize
        // events, no raw-tty input forwarding (we still inject bytes via the
        // child's stdin), and no terminal-control sequences from the recorder
        // (the child's own output is captured verbatim, including any ANSI
        // sequences the child emits).
        #[cfg(not(windows))]
        let (
            pty_writer,
            recorder_handle,
            child_killer,
            rx,
            residual_process_group,
            pty_control,
            child_pid,
        ) = Self::spawn_pty_backend(&config)?;
        #[cfg(windows)]
        let (pty_writer, recorder_handle, child_killer, rx, reader_threads) =
            Self::spawn_piped_backend(&config)?;
        #[cfg(windows)]
        let child_pid: Option<u32> = None;

        // Create recording session
        let mut recording_session = RecordingSession::new(
            pty_writer,
            recorder_handle,
            child_killer,
            rx,
            writer,
            None, // No terminal state tracking
        );
        #[cfg(windows)]
        recording_session.set_auxiliary_capture_threads(reader_threads);
        #[cfg(unix)]
        if let Some(process_group) = residual_process_group {
            recording_session.set_residual_process_group(process_group);
        }
        // Followers' resizes (the viewers' effective grid) reach this PTY.
        #[cfg(not(windows))]
        recording_session.set_pty_control(&pty_control);

        // Enable event fusion buffer for snapshot/session-event correlation.
        // The fusion buffer correlates snapshots with session file events via
        // tool_use_id, enabling precise AHR timeline construction.
        // See: specs/AHR-Event-Fusion.md
        let workspace_root = std::path::PathBuf::from(&config.command)
            .parent()
            .unwrap_or(std::path::Path::new("."))
            .to_path_buf();
        recording_session.enable_fusion_buffer(crate::event_fusion::FusionConfig {
            workspace_root,
            ..Default::default()
        });
        // OpenTelemetry (M3): the snapshots this session registers bracket
        // the traced commands' spans.
        if let Some(telemetry) = &config.telemetry {
            recording_session.attach_telemetry(telemetry.clone());
        }

        // M4: install the executor-side eager file-link scanner when a workspace
        // root is configured. The workspace filename index is built once here
        // (at the viewed snapshot) and reused for the whole recording.
        if let Some(ref root) = config.link_resolver_root {
            match crate::link_resolver::WorkspaceIndex::build(root) {
                Ok(index) => {
                    let resolver = crate::link_resolver::LinkResolver::new(
                        index,
                        None,
                        std::collections::HashSet::new(),
                    );
                    recording_session
                        .set_link_scanner(crate::link_resolver::TerminalLinkScanner::new(resolver));
                    info!(root = %root.display(), "Installed eager file-link scanner");
                }
                Err(e) => {
                    warn!(root = %root.display(), error = %e, "Failed to build workspace index for link resolver");
                }
            }
        }

        let running = Arc::new(AtomicBool::new(true));
        let shutdown_notify = Arc::new(Notify::new());

        Ok(Self {
            config,
            session_socket,
            pty_source: Some(PtySource::Spawned(recording_session)),
            inject_rx,
            inject_tx,
            resize_rx,
            snapshot_rx: None,
            session_event_rx: None,
            session_event_source_stop: None,
            session_event_source_stop_notice: None,
            running,
            shutdown_notify,
            child_pid,
        })
    }

    /// Session-Sharing M16: install a receiver of externally-injected terminal
    /// snapshot-moments (in-VM AgentHarborFS-snapshot correlation). Call this after
    /// [`PassthroughRecorder::start`] and before [`PassthroughRecorder::run`].
    /// Each received [`RecorderSnapshotMoment`] causes the recorder to write a
    /// correlated `RecSnapshot` into the main recording at the current PTY byte
    /// anchor. Only the spawned-command event loop (`run_spawned`, the in-VM
    /// path) consumes it.
    pub fn set_snapshot_receiver(&mut self, rx: mpsc::UnboundedReceiver<RecorderSnapshotMoment>) {
        self.snapshot_rx = Some(rx);
    }

    /// FM1 (passthrough): install a channel over which the caller feeds native
    /// session-file events into this recorder's [`EventFusionBuffer`], and
    /// return the sender.
    ///
    /// Call this after [`PassthroughRecorder::start`] and before
    /// [`PassthroughRecorder::run`]. Each [`SessionEventFeed`] sent on the
    /// returned handle is drained by the spawned-command event loop
    /// ([`Self::run_spawned`]) and routed into the SAME fusion buffer the
    /// recorder already enabled at `start` — via
    /// [`RecordingSession::feed_session_event`] — so `ToolUse` events buffer
    /// awaiting their correlated snapshot (`expects_snapshot = true`) and
    /// message/thought/tool_result events flush immediately, exactly as on the
    /// foreground `ah agent record` path. No fusion logic is duplicated here.
    ///
    /// The caller owns the sender's lifetime: dropping it (e.g. when the
    /// per-agent watcher stops) closes the drain arm cleanly.
    pub fn session_event_feed_sender(&mut self) -> mpsc::Sender<SessionEventFeed> {
        self.install_session_event_feed(None)
    }

    /// Install a native-session feed whose producer is stopped and drained as
    /// part of recorder finalization.
    ///
    /// The recorder sets `source_stop` immediately after the recorded child
    /// exits, then waits for the producer to finish its bounded catch-up and
    /// close the feed. This ordering prevents late native events from arriving
    /// after the AHR writer has already been finalized.
    ///
    /// `stop_notice`, when given, is notified (`Notify::notify_waiters`) when
    /// `source_stop` is set, so a producer waiting for changes learns it at
    /// once instead of polling the flag (`specs/AHR-Event-Fusion.md`
    /// § "Tail wakeups").
    pub fn session_event_feed_sender_with_source_stop(
        &mut self,
        source_stop: Arc<AtomicBool>,
        stop_notice: Option<Arc<tokio::sync::Notify>>,
    ) -> mpsc::Sender<SessionEventFeed> {
        self.session_event_source_stop_notice = stop_notice;
        self.install_session_event_feed(Some(source_stop))
    }

    fn install_session_event_feed(
        &mut self,
        source_stop: Option<Arc<AtomicBool>>,
    ) -> mpsc::Sender<SessionEventFeed> {
        let (tx, rx) = mpsc::channel::<SessionEventFeed>(SESSION_EVENT_FEED_CAPACITY);
        self.session_event_rx = Some(rx);
        self.session_event_source_stop = source_stop;
        tx
    }

    /// FM1 (passthrough): append a `EVENT_TAG_SESSION_INFO` `RecAgentEvent` to
    /// the recording before the run loop starts.
    ///
    /// Used by the headless launcher to persist the monitoring-capabilities
    /// profile (carrying `event_fusion = "full"` when the session watcher is
    /// active) into the passthrough AHR, mirroring the foreground
    /// `write_monitoring_capabilities_event` on the `execute()` path. Spawned
    /// and remote-command sources both carry a host-owned `RecordingSession`;
    /// external PTY sources remain a no-op.
    pub fn write_session_info_record(&self, event_idx: u32, payload: Vec<u8>) -> Result<()> {
        let session = match self.pty_source.as_ref() {
            Some(PtySource::Spawned(session) | PtySource::Remote { session, .. }) => Some(session),
            _ => None,
        };
        if let Some(session) = session {
            // OpenTelemetry (M3): a recorded event drives the session's turn
            // model and prevented-halts count, whichever way it is recorded.
            if let Some(telemetry) = session.telemetry() {
                match serde_json::from_slice::<ah_rest_api_contract::SessionEvent>(&payload) {
                    Ok(event) => telemetry.observe_session_event(&event),
                    Err(error) => debug!(%error, "session-info record is not a session event"),
                }
            }
            session.append_record(crate::Record::AgentEvent(
                crate::format::RecAgentEvent::new(
                    crate::now_ns(),
                    event_idx,
                    crate::format::EVENT_TAG_SESSION_INFO,
                    payload,
                ),
            ))?;
        }
        Ok(())
    }

    /// A sender of bytes to the agent's terminal, through the same path
    /// followers' keystrokes take (and so counted by the input gate). The
    /// upgrade driver types the agent's quit with it.
    pub fn input_sender(&self) -> mpsc::UnboundedSender<Vec<u8>> {
        self.inject_tx.clone()
    }

    /// The pid of the command this recorder spawned, when it spawned one
    /// locally through the PTY backend: the agent whose direct children are
    /// the commands the session's `ah.command_exec` spans describe.
    pub fn child_pid(&self) -> Option<u32> {
        self.child_pid
    }

    /// The session socket's followers and screen, when this recorder serves a
    /// session socket.
    pub fn follower_feed(&self) -> Option<FollowerFeed> {
        self.session_socket.as_ref().map(|socket| FollowerFeed {
            backlog: socket.backlog.clone(),
            tx: socket.tx.clone(),
        })
    }

    /// Return a sendable handle that can stop this recorder from another task
    /// or thread.
    pub fn shutdown_handle(&self) -> PassthroughRecorderShutdown {
        PassthroughRecorderShutdown {
            running: self.running.clone(),
            notify: self.shutdown_notify.clone(),
            handover: self.config.handover.clone(),
        }
    }

    /// Spawn the child under a PTY using portable-pty (Unix and Linux path).
    ///
    /// Returns the PTY writer (the master's write side, for input injection),
    /// the recorder thread handle, the cloned child killer, and the receiver
    /// of `PtyEvent` produced by the capture loop in `PtyRecorder::start_capture`.
    #[cfg(not(windows))]
    // reason: tuple return groups the four PTY handles produced together at
    // spawn; factoring into a named struct buys little since the call site
    // immediately destructures all four.
    #[allow(clippy::type_complexity)]
    fn spawn_pty_backend(
        config: &PassthroughRecorderConfig,
    ) -> Result<(
        Option<Box<dyn std::io::Write + Send>>,
        std::thread::JoinHandle<Result<()>>,
        Box<dyn portable_pty::ChildKiller + Send + Sync>,
        mpsc::UnboundedReceiver<PtyEvent>,
        Option<crate::pty_utils::ResidualPtyProcessGroup>,
        crate::pty::PtyController,
        Option<u32>,
    )> {
        // SC17: merge any MITM proxy env + trace-shim env on top of the
        // caller's baseline env before handing to portable-pty. The
        // child sees exactly one merged set; the trace-shim's LD_PRELOAD
        // is prepended so anything the caller already set keeps loading
        // (stackable-hooks semantics).
        let pty_config = PtyRecorderConfig {
            cols: config.pty_cols,
            rows: config.pty_rows,
            env_vars: compose_recorder_env(config),
            env_remove: config.env_remove.clone(),
            cwd: config.cwd.clone(),
            non_interactive: config.non_interactive,
            session_cgroup_join: config.session_cgroup_join.clone(),
            ..Default::default()
        };

        let (mut recorder, rx) = PtyRecorder::spawn(&config.command, &config.args, pty_config)
            .context("Failed to spawn command in PTY")?;
        let residual_process_group = recorder.residual_process_group();
        let child_pid = recorder.child_pid();

        info!("Command spawned in PTY");

        let pty_writer = recorder.take_writer();
        let (recorder_handle, child_killer, pty_control) = recorder.start_capture_and_get_killer();
        Ok((
            pty_writer,
            recorder_handle,
            child_killer,
            rx,
            residual_process_group,
            pty_control,
            child_pid,
        ))
    }

    /// Spawn the child with piped stdio and bridge its output to a
    /// `PtyEvent` channel (Windows path).
    ///
    /// This bypasses portable-pty entirely on Windows. The child is spawned
    /// with `std::process::Command`; stdout/stderr are piped and pumped by
    /// two dedicated OS threads into `PtyEvent::Data` frames. A third
    /// thread joins the reader threads, waits for the child, and emits
    /// `PtyEvent::Exit` so the recorder event loop unblocks — matching the
    /// Unix PTY semantics consumed by `run_spawned`. The child killer is
    /// cloned from the live child using portable-pty's existing
    /// `ChildKiller for std::process::Child` impl, which gives a
    /// `Send + Sync` handle independent of the reader threads.
    ///
    /// **Stdin behaviour:** `Stdio::null()` is used so the child sees an
    /// empty stdin (immediate EOF on read). This matches the pre-existing
    /// `--non-interactive` contract that headless agents (codex, opencode,
    /// claude-code, etc.) rely on — `Stdio::piped()` here would leave an
    /// open named pipe with no data, and any child that calls `read(stdin)`
    /// during startup (interactive-mode detection, TTY probing, prompt
    /// loops) would block until kingdom come. The Unix path doesn't have
    /// this problem because the PTY master signals readiness via its own
    /// state, not by EOF on the slave. Input injection from
    /// session-socket followers (the `inject_rx` channel) is consequently
    /// a no-op on Windows — same as before this commit; making it
    /// functional requires switching the child to `Stdio::piped()` only
    /// when a follower is actively attached AND closing the writer
    /// otherwise, which is best done as a follow-up. See
    /// `specs/Command-Execution-Tracing.md` § "Platform Backends".
    #[cfg(windows)]
    fn spawn_piped_backend(config: &PassthroughRecorderConfig) -> Result<PipedBackend> {
        use portable_pty::ChildKiller;
        use std::io::Read;
        use std::process::{Command, Stdio};

        // The non-interactive defaults, as the PTY backend applies them in
        // `PtyRecorder::build_pty_command`.
        let mut args = config.args.clone();
        let mut env = compose_recorder_env(config);
        crate::non_interactive::apply_non_interactive_launch(
            config.non_interactive,
            &config.command,
            &mut args,
            &mut env,
        );
        let mut cmd = Command::new(&config.command);
        cmd.args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // `Command` inherits this process's environment: withhold the vault
        // unlock secret as the PTY backend does (Self-Hosted-Fleet.md § 3.6.5).
        crate::pty::withhold_vault_secret_env(&mut cmd, &env);
        // And the variables this recording's caller withholds, as the PTY
        // backend does.
        // And the telemetry vendors' credentials, unless the recorded command
        // exports itself, as the PTY backend does.
        for key in config.env_remove.iter().cloned().chain(
            crate::pty::telemetry_credentials_withheld_from(&config.command),
        ) {
            if !env.iter().any(|(name, _)| name.eq_ignore_ascii_case(&key)) {
                cmd.env_remove(&key);
            }
        }
        if let Some(cwd) = &config.cwd {
            // cwd and `$PWD` together: the recorded child is frequently a
            // Node/Bun agent CLI, which can resolve its project root from `$PWD`
            // rather than from `getcwd()`. Applied BEFORE the env merge below so
            // a caller that supplied its own `PWD` in `config.env_vars` still
            // wins. See `ah_core::child_working_dir`.
            ah_core::child_working_dir::set_child_working_dir(&mut cmd, cwd);
        }
        // SC17: merge MITM proxy env + trace-shim env on top of the
        // caller's baseline env. Note: Windows does not honour
        // LD_PRELOAD/DYLD_INSERT_LIBRARIES, so `compose_recorder_env`'s
        // shim-injection path is a no-op on Windows — the MITM proxy
        // env still flows through unchanged.
        for (key, value) in env {
            cmd.env(key, value);
        }

        let mut child = if config.require_confirmed_retirement {
            PipedChild::Contained(
                ah_proc_contain::windows::WindowsCommandJob::spawn(cmd).with_context(|| {
                    format!("Failed to contain `{}` with piped stdio", config.command)
                })?,
            )
        } else {
            PipedChild::Uncontained(cmd.spawn().with_context(|| {
                format!("Failed to spawn `{}` with piped stdio", config.command)
            })?)
        };

        info!(
            pid = child.id(),
            "Command spawned with piped stdio (Windows)"
        );

        let stdout = child.stdout().expect("stdout was configured as piped");
        let stderr = child.stderr().expect("stderr was configured as piped");
        let child_killer = match &child {
            PipedChild::Uncontained(child) => ChildKiller::clone_killer(child),
            PipedChild::Contained(child) => Box::new(CommandJobKiller(child.control.clone()))
                as Box<dyn ChildKiller + Send + Sync>,
        };

        // No PTY writer on Windows: stdin is `Stdio::null()` (immediate EOF
        // on read), so input injection from followers becomes a no-op —
        // see the doc comment above for the rationale and the follow-up
        // path.
        let pty_writer: Option<Box<dyn std::io::Write + Send>> = None;

        let (tx, rx) = mpsc::unbounded_channel::<PtyEvent>();

        let tx_stdout = tx.clone();
        let stdout_handle = std::thread::spawn(move || {
            let mut reader = stdout;
            let mut buf = vec![0u8; 8192];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if tx_stdout.send(PtyEvent::Data(buf[..n].to_vec())).is_err() {
                            break;
                        }
                    }
                    Err(e) => {
                        let _ = tx_stdout.send(PtyEvent::Error(format!("stdout read error: {e}")));
                        break;
                    }
                }
            }
        });

        let tx_stderr = tx.clone();
        let stderr_handle = std::thread::spawn(move || {
            let mut reader = stderr;
            let mut buf = vec![0u8; 8192];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if tx_stderr.send(PtyEvent::Data(buf[..n].to_vec())).is_err() {
                            break;
                        }
                    }
                    Err(e) => {
                        let _ = tx_stderr.send(PtyEvent::Error(format!("stderr read error: {e}")));
                        break;
                    }
                }
            }
        });

        let reader_threads = Arc::new(std::sync::Mutex::new(vec![stdout_handle, stderr_handle]));
        let readers_for_capture = reader_threads.clone();
        #[cfg(test)]
        let capture_failure = config.test_capture_failure_before_retirement;
        let recorder_handle = std::thread::spawn(move || -> Result<()> {
            #[cfg(test)]
            assert!(
                capture_failure != Some(true),
                "injected capture failure before root retirement"
            );
            // In managed mode, observe the root independently of pipe EOF.
            // A descendant may keep a pipe open after its parent exits. The
            // retained Job retires all descendants before the readers join.
            let confirmed_status = if let PipedChild::Contained(contained) = &child {
                let status = loop {
                    match contained.wait() {
                        Ok(status) => break status,
                        Err(error) => {
                            warn!(%error, "Owned command root wait remains pending");
                            std::thread::sleep(Duration::from_millis(100));
                        }
                    }
                };
                loop {
                    match contained.control.terminate_and_wait(Duration::from_secs(10)) {
                        Ok(()) => break,
                        Err(error) => {
                            warn!(%error, "Owned command Job cleanup remains pending");
                            std::thread::sleep(Duration::from_millis(100));
                        }
                    }
                }
                Some(status)
            } else {
                None
            };
            // Reader threads exit on EOF when the child closes its stdio.
            // Joining them before `child.wait()` ensures all buffered output
            // has been forwarded to the event channel before the consumer
            // sees `PtyEvent::Exit` — same ordering invariant the Unix path
            // gives us when ConPTY/PTY EOFs precede child exit.
            // Join BOTH readers even if the first panics. A successful root
            // exit alone must not erase capture failure from strict evidence.
            let capture = crate::pty::join_capture_readers(&readers_for_capture);
            let status = match confirmed_status {
                Some(status) => status,
                None => child.wait().context("child.wait() failed")?,
            };
            let exit_code = status.code().map(|c| c as u32);
            #[cfg(unix)]
            let signaled = std::os::unix::process::ExitStatusExt::signal(&status).is_some();
            #[cfg(not(unix))]
            let signaled = false;
            #[cfg(test)]
            assert!(
                capture_failure != Some(false),
                "injected capture failure after root retirement"
            );
            debug!(?exit_code, "piped child exited");
            let _ = tx.send(PtyEvent::Exit {
                code: exit_code,
                signaled,
            });
            if confirmed_status.is_some() {
                capture?;
            } else if let Err(error) = capture {
                error!(%error, "piped recording reader failed");
            }
            Ok(())
        });

        Ok((
            pty_writer,
            recorder_handle,
            child_killer,
            rx,
            reader_threads,
        ))
    }

    /// Create a passthrough recorder from an externally-provided PTY master.
    ///
    /// This is useful when the PTY was created elsewhere (e.g., by a CLI) and the
    /// slave side was sent to another process (e.g., a daemon via SCM_RIGHTS).
    /// The recorder will relay data between the PTY master and the session socket,
    /// allowing followers to observe and interact with the remote process.
    ///
    /// Only available on Unix where `nix::pty::openpty()` is used.
    #[cfg(unix)]
    pub async fn from_pty_master(
        pty_master: PtyMasterHandle,
        config: PassthroughRecorderConfig,
    ) -> Result<Self> {
        // Keep external-PTY construction side-effect free on invalid input:
        // session sockets are created immediately below this guard.
        crate::validate_terminal_dimensions(config.pty_cols, config.pty_rows)?;
        info!(
            pty_fd = pty_master.as_raw_fd(),
            session_socket = ?config.session_socket_path,
            "Starting passthrough recorder with external PTY"
        );

        // Channels for follower-driven input injection and resize events
        let (inject_tx, inject_rx) = mpsc::unbounded_channel::<Vec<u8>>();
        let (resize_tx, resize_rx) = mpsc::unbounded_channel::<(u16, u16)>();

        // Set up session socket if configured
        let session_socket = if let Some(ref socket_path) = config.session_socket_path {
            Some(
                SessionSocket::start(
                    socket_path,
                    inject_tx.clone(),
                    resize_tx.clone(),
                    config.session_socket_max_frames,
                    config.session_socket_max_bytes,
                    config.follower_send_timeout_ms,
                    (config.pty_cols, config.pty_rows),
                )
                .await?,
            )
        } else {
            None
        };

        // Split the PTY master into read/write halves
        let (reader, writer) = pty_master.split();
        let writer = Arc::new(tokio::sync::Mutex::new(writer));

        let running = Arc::new(AtomicBool::new(true));
        let shutdown_notify = Arc::new(Notify::new());

        Ok(Self {
            config,
            session_socket,
            pty_source: Some(PtySource::External { reader, writer }),
            inject_rx,
            inject_tx,
            resize_rx,
            snapshot_rx: None,
            session_event_rx: None,
            session_event_source_stop: None,
            session_event_source_stop_notice: None,
            running,
            shutdown_notify,
            child_pid: None,
        })
    }

    /// Create a passthrough recorder whose command runs on a *remote* daemon's
    /// command-exec service (SSH-Remote-Sessions M3, §4.5).
    ///
    /// `stream` is an already-connected, bidirectional channel to the remote
    /// command-exec service (typically the local end of an `ssh
    /// StreamLocalForward` AF_UNIX forward, but any
    /// `AsyncRead + AsyncWrite + Send` stream works — the unit tests drive a
    /// `tokio::io::duplex` pair against a mock service).
    ///
    /// This constructor performs the spawn handshake synchronously: it sends a
    /// [`SpawnRequest`] built from `config.command`/`args`/`env_vars` and the
    /// initial PTY size, then awaits the [`SpawnAck`]. On a failed spawn it
    /// returns the daemon's error. On success it starts a background task that
    /// decodes the remote `TaskManagerMessage` stream into a [`RecordingSession`]
    /// (so the `.ahr` writer, fusion buffer, and finalize path are byte-identical
    /// to the local spawned path), and stores the write half so follower input,
    /// resize, and signals are forwarded back to the remote PTY.
    pub async fn from_remote_command_exec<S>(
        stream: S,
        config: PassthroughRecorderConfig,
    ) -> Result<Self>
    where
        S: AsyncRead + AsyncWrite + Send + Unpin + 'static,
    {
        // The remote constructor creates local recording resources and sends a
        // spawn request, so dimensions must be rejected before either action.
        crate::validate_terminal_dimensions(config.pty_cols, config.pty_rows)?;
        let diagnostic_args = redact_cli_args_for_diagnostics(&config.args);
        info!(
            command = %config.command,
            args = ?diagnostic_args,
            "Starting passthrough recorder with remote command-exec source"
        );

        // Channels for follower-driven input injection and resize events.
        let (inject_tx, inject_rx) = mpsc::unbounded_channel::<Vec<u8>>();
        let (resize_tx, resize_rx) = mpsc::unbounded_channel::<(u16, u16)>();

        // Session socket (followers observe exactly as in a local run).
        let session_socket = if let Some(ref socket_path) = config.session_socket_path {
            Some(
                SessionSocket::start(
                    socket_path,
                    inject_tx.clone(),
                    resize_tx.clone(),
                    config.session_socket_max_frames,
                    config.session_socket_max_bytes,
                    config.follower_send_timeout_ms,
                    (config.pty_cols, config.pty_rows),
                )
                .await?,
            )
        } else {
            None
        };

        // AHR writer (parity with run_spawned: the remote path writes the .ahr).
        let writer = if let Some(ref path) = config.out_file {
            let writer_config = WriterConfig::default().with_brotli_quality(config.brotli_q);
            Some(
                AhrWriter::create_or_append(path, writer_config, config.append_recording)
                    .context("Failed to open the AHR writer")?,
            )
        } else {
            None
        };

        // Split the stream: the reader half feeds the RecordingSession; the
        // writer half forwards follower input/resize/signals.
        let (mut reader, mut writer_half) = tokio::io::split(stream);

        // Spawn handshake: send the SpawnRequest and await the SpawnAck before
        // building the recording session.
        // The non-interactive defaults travel to the remote daemon in the
        // spawn request, because the remote command-exec service spawns the
        // child itself.
        let mut remote_args = config.args.clone();
        let mut remote_env = compose_recorder_env(&config);
        // `|_| false`: the remote host's environment is not this process's.
        // Honouring "never over the operator's own value" there can only
        // mean the values carried in this request, which
        // `apply_non_interactive_env_defaults_with` checks for itself; the
        // local environment would answer a remote question with local facts
        // (`apply_non_interactive_launch_with`).
        crate::non_interactive::apply_non_interactive_launch_with(
            config.non_interactive,
            &config.command,
            &mut remote_args,
            &mut remote_env,
            |_| false,
        );
        let spawn_req = SpawnRequest::new(
            &config.command,
            &remote_args,
            &remote_env,
            config.cwd.as_deref().and_then(std::path::Path::to_str),
            config.pty_cols,
            config.pty_rows,
        );
        spawn_req
            .write_to(&mut writer_half)
            .await
            .context("failed to send remote SpawnRequest")?;
        let ack = SpawnAck::read_from(&mut reader)
            .await
            .context("failed to read remote SpawnAck")?;
        if !ack.ok {
            anyhow::bail!("remote command-exec spawn failed: {}", ack.error_str());
        }
        info!(pid = ack.pid, "remote command spawned");

        // The PtyEvent channel the RecordingSession will consume.
        let (event_tx, event_rx) = mpsc::unbounded_channel::<PtyEvent>();

        // Terminal state so the RecordingSession emits the initial resize
        // record at the configured geometry — matching the spawned path.
        let recording_terminal_state = Some(std::rc::Rc::new(std::cell::RefCell::new(
            crate::TerminalState::new(config.pty_rows, config.pty_cols),
        )));

        // Build the RecordingSession with a no-op capture thread and killer:
        // the remote daemon owns the real PTY/child, so there is no local
        // thread to join and nothing local to kill. The reader task below is
        // what actually drives the rx channel.
        let recorder_thread = std::thread::spawn(|| Ok(()));
        let child_killer =
            Box::new(NoopChildKiller) as Box<dyn portable_pty::ChildKiller + Send + Sync>;
        let mut recording_session = RecordingSession::new(
            None, // no local PTY writer; input is forwarded over the network
            recorder_thread,
            child_killer,
            event_rx,
            writer,
            recording_terminal_state,
        );

        let workspace_root = std::path::PathBuf::from(&config.command)
            .parent()
            .unwrap_or(std::path::Path::new("."))
            .to_path_buf();
        recording_session.enable_fusion_buffer(crate::event_fusion::FusionConfig {
            workspace_root,
            ..Default::default()
        });
        // OpenTelemetry (M3): the snapshots this session registers bracket
        // the traced commands' spans.
        if let Some(telemetry) = &config.telemetry {
            recording_session.attach_telemetry(telemetry.clone());
        }

        // Background task: decode the remote TaskManagerMessage stream into
        // PtyEvents for the RecordingSession. Server -> client frames are
        // PtyData / PtyResize / PtyExit. A transport error is not equivalent to
        // an observed child exit: report it separately so shutdown callers are
        // never given false confirmation that the remote child terminated.
        let reader_task = tokio::spawn(async move {
            loop {
                match TaskManagerMessage::read_from(&mut reader).await {
                    Ok(TaskManagerMessage::PtyData(bytes)) => {
                        if event_tx.send(PtyEvent::Data(bytes)).is_err() {
                            break;
                        }
                    }
                    Ok(TaskManagerMessage::PtyResize((cols, rows))) => {
                        if let Err(error) = crate::validate_terminal_dimensions(cols, rows) {
                            warn!(%error, "Ignoring invalid resize from remote PTY");
                            continue;
                        }
                        if event_tx.send(PtyEvent::Resize { cols, rows }).is_err() {
                            break;
                        }
                    }
                    Ok(TaskManagerMessage::PtyExit(code)) => {
                        let code = if code == u32::MAX { None } else { Some(code) };
                        let signaled = read_remote_exit_signal(&mut reader).await;
                        let _ = event_tx.send(PtyEvent::Exit { code, signaled });
                        break;
                    }
                    Ok(other) => {
                        trace!(?other, "ignoring unexpected remote command-exec frame");
                    }
                    Err(e) => {
                        debug!(error = %e, "remote command-exec stream closed");
                        let _ = event_tx.send(PtyEvent::Error(format!(
                            "remote command-exec stream closed before PtyExit: {e}"
                        )));
                        break;
                    }
                }
            }
        });

        let running = Arc::new(AtomicBool::new(true));
        let shutdown_notify = Arc::new(Notify::new());

        let remote_writer: Arc<tokio::sync::Mutex<Box<dyn AsyncWrite + Unpin + Send>>> =
            Arc::new(tokio::sync::Mutex::new(Box::new(writer_half)));

        Ok(Self {
            config,
            session_socket,
            pty_source: Some(PtySource::Remote {
                session: recording_session,
                remote_writer,
                reader_task,
            }),
            inject_rx,
            inject_tx,
            resize_rx,
            snapshot_rx: None,
            session_event_rx: None,
            session_event_source_stop: None,
            session_event_source_stop_notice: None,
            running,
            shutdown_notify,
            child_pid: None,
        })
    }

    /// Run the recorder event loop until the command exits
    ///
    /// This method blocks until the PTY process exits, processing PTY events,
    /// broadcasting to followers, and handling injected input/resize events.
    ///
    /// Returns `RecordingResult` containing both exit status and output statistics.
    pub async fn run(&mut self) -> Result<RecordingResult> {
        let pty_source = self.pty_source.take().context("PTY source already consumed")?;

        let mut result = match pty_source {
            PtySource::Spawned(session) => self.run_spawned(session).await,
            #[cfg(unix)]
            PtySource::External { reader, writer } => self.run_external_pty(reader, writer).await,
            PtySource::Remote {
                session,
                remote_writer,
                reader_task,
            } => self.run_remote_pty(session, remote_writer, reader_task).await,
        };

        let handed_over = matches!(&result, Ok(result) if result.handed_over);
        if let (true, Some(socket)) = (handed_over, self.session_socket.as_mut()) {
            // A hand-over keeps no late joiners waiting: the next runner
            // serves the socket from here.
            socket.release_without_unlink().await;
            info!("Session socket released for the next runner");
        } else if let Some(socket) = self.session_socket.as_mut() {
            if self.config.session_socket_grace_period_ms > 0
                && (!self.config.require_confirmed_retirement
                    || self.running.load(Ordering::SeqCst))
            {
                let grace_period =
                    Duration::from_millis(self.config.session_socket_grace_period_ms);
                info!(
                    grace_period_ms = self.config.session_socket_grace_period_ms,
                    "Keeping session socket open for grace period to allow late-joining followers"
                );
                if self.config.require_confirmed_retirement {
                    tokio::select! {
                        _ = tokio::time::sleep(grace_period) => {}
                        _ = self.shutdown_notify.notified() => {}
                    }
                } else {
                    tokio::time::sleep(grace_period).await;
                }
            }
            if self.config.require_confirmed_retirement {
                if let Some(error) = socket.shutdown_and_wait().await {
                    match &mut result {
                        Ok(result) => append_recording_error(&mut result.recording_error, error),
                        Err(_) => {
                            warn!(%error, "Session socket tasks failed after physical retirement")
                        }
                    }
                }
            } else {
                socket.shutdown().await;
            }
            info!("Session socket closed");
        }

        let result = result?;

        info!(
            exit_code = ?result.exit_status.code,
            total_output_bytes = result.stats.total_output_bytes,
            total_lines = result.stats.total_lines,
            "Passthrough recorder completed"
        );

        Ok(result)
    }

    /// Run the event loop for a spawned command (original behavior)
    async fn run_spawned(&mut self, mut session: RecordingSession) -> Result<RecordingResult> {
        info!("Starting passthrough recorder event loop (spawned mode)");
        if let Some(gate) = &self.config.input_gate {
            session.set_input_gate(gate.clone());
        }

        let mut exit_status = ExitStatus {
            code: None,
            signaled: false,
        };
        let mut stats = RecordingStats::new();
        let mut inject_rx_open = true;
        let mut resize_rx_open = true;
        let mut termination_requested = false;
        let mut exit_observed = false;
        // The agent ended as the hand-over of an upgrade (`crate::handover`).
        let mut handed_over = false;
        // A quiet command supplies no data/EOF to wake cleanup. Retry a failed
        // retained kill and observe capture-worker failure without requiring
        // another client request or an unrelated output frame.
        let mut cleanup_tick = tokio::time::interval(Duration::from_millis(100));
        cleanup_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // Session-Sharing M16: externally-injected terminal snapshot-moments
        // (in-VM AgentHarborFS-snapshot correlation). Taken out of `self` so the
        // select loop can borrow it mutably; `None` for the host/leader path.
        let mut snapshot_rx = self.snapshot_rx.take();
        // AHR-local monotonic snapshot id for the RecSnapshot records this loop
        // writes; the AgentHarborFS snapshot id it correlates with rides on the label.
        let mut next_correlated_snapshot_id: u64 = 1;

        // FM1 (passthrough): native session-file events fed by the caller's
        // per-agent watcher. Taken out of `self` so the select loop can borrow
        // it mutably; `None` when no watcher is active (parity with the
        // pre-FM1 passthrough behavior — nothing to drain, no regression).
        let mut session_event_rx = self.session_event_rx.take();
        let session_event_source_stop = self.session_event_source_stop.take();
        let session_event_source_stop_notice = self.session_event_source_stop_notice.take();
        let session_feed_active = session_event_rx.is_some();
        // Periodically flush fusion items whose correlated snapshot never
        // arrived (e.g. a read-only ToolUse with no shim snapshot), mirroring
        // the foreground `fusion_flush_tick`.
        let mut fusion_flush_tick = tokio::time::interval(Duration::from_secs(1));
        fusion_flush_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // Main event loop - process PTY events, injected input, and resize events
        loop {
            trace!("Recorder event loop tick");
            if self.config.require_confirmed_retirement && session.capture_failure_observed() {
                // A dead coordinator can leave live writers keeping rx open.
                // Transition to owned physical cleanup; never wait for a
                // channel EOF that those surviving processes cannot produce.
                break;
            }

            // Check for shutdown signal
            if !self.running.load(Ordering::SeqCst) && !termination_requested {
                info!("Received shutdown signal, terminating");
                match session.kill_child() {
                    Ok(()) => termination_requested = true,
                    Err(e) => error!(
                        "Failed to kill child process; retained retry pending: {}",
                        e
                    ),
                }
                if !self.config.require_confirmed_retirement {
                    break;
                }
            }

            let recording_flush_deadline = session.recording_flush_deadline();
            tokio::select! {
                _ = cleanup_tick.tick(), if self.config.require_confirmed_retirement => {}
                _ = self.shutdown_notify.notified() => {
                    info!("Received shutdown notification");
                    self.running.store(false, Ordering::SeqCst);
                    if !self.config.require_confirmed_retirement {
                        if let Err(e) = session.kill_child() {
                            error!("Failed to kill child process: {}", e);
                        }
                        break;
                    }
                }

                // Handle injected input from followers
                injected = self.inject_rx.recv(), if inject_rx_open => {
                    match injected {
                        Some(bytes) => {
                            debug!("Processing injected input ({} bytes)", bytes.len());
                            let _ = session.write_input(&bytes);
                        }
                        None => {
                            inject_rx_open = false;
                            debug!("Follower input channel closed; disabling injected-input branch");
                        }
                    }
                }

                // Handle resize events from followers
                resize = self.resize_rx.recv(), if resize_rx_open => {
                    match resize {
                        Some((cols, rows)) => {
                            // The effective grid of the session's active viewers
                            // (TSIZE-AREQ5): the agent gets SIGWINCH from it.
                            match session.resize_pty(cols, rows) {
                                Ok(true) => debug!(cols, rows, "resized the PTY"),
                                Ok(false) => debug!(
                                    cols,
                                    rows,
                                    "this session's PTY is not local; resize not applied here"
                                ),
                                Err(error) => warn!(
                                    cols,
                                    rows,
                                    error = %format!("{error:#}"),
                                    "could not resize the PTY"
                                ),
                            }
                        }
                        None => {
                            resize_rx_open = false;
                            debug!("Follower resize channel closed; disabling resize branch");
                        }
                    }
                }

                // Session-Sharing M16: externally-injected terminal
                // snapshot-moments (in-VM AgentHarborFS-snapshot correlation). Write a
                // correlated `RecSnapshot` into the MAIN recording at the current
                // PTY byte anchor so the M13 moment index is non-empty for in-VM
                // sessions and each moment carries its AgentHarborFS snapshot id.
                maybe_moment = async {
                    match snapshot_rx.as_mut() {
                        Some(rx) => rx.recv().await,
                        None => std::future::pending::<Option<RecorderSnapshotMoment>>().await,
                    }
                } => {
                    match maybe_moment {
                        Some(moment) => {
                            let ts = moment.ts_ns.unwrap_or_else(crate::writer::now_ns);
                            match session.process_snapshot_event_with_correlation(
                                next_correlated_snapshot_id,
                                Some(&moment.label),
                                ts,
                                None,
                                0,
                            ) {
                                Ok(()) => {
                                    debug!(
                                        snapshot_id = next_correlated_snapshot_id,
                                        label = %moment.label,
                                        "Wrote correlated terminal snapshot-moment (M16)"
                                    );
                                    next_correlated_snapshot_id += 1;
                                }
                                Err(e) => {
                                    error!(error = %e, "Failed to write correlated snapshot moment");
                                }
                            }
                        }
                        None => {
                            debug!("Snapshot-moment channel closed; disabling snapshot branch");
                            snapshot_rx = None;
                        }
                    }
                }

                // FM1 (passthrough): native session-file events parsed by the
                // caller's per-agent watcher — route each into the SAME fusion
                // buffer enabled at `start`, so the AHR gains correlated
                // RecSnapshot + RecAgentEvent records (tool/thought/message).
                feed = async {
                    match session_event_rx.as_mut() {
                        Some(rx) => rx.recv().await,
                        None => std::future::pending::<Option<SessionEventFeed>>().await,
                    }
                } => {
                    match feed {
                        Some(feed) => {
                            if let Err(e) = session.feed_session_event(
                                feed.tool_use_id.as_deref(),
                                feed.event_kind_tag,
                                feed.payload,
                                feed.expects_snapshot,
                            ) {
                                warn!("Failed to feed native session event into fusion buffer: {}", e);
                            }
                        }
                        None => {
                            debug!("Session-file feed channel closed; disabling feed branch");
                            session_event_rx = None;
                        }
                    }
                }

                // FM1 (passthrough): periodically flush fusion items whose
                // correlation counterpart never arrived, so they are not
                // stranded until session end.
                _ = fusion_flush_tick.tick(), if session_feed_active => {
                    if let Err(e) = session.flush_fusion_timed_out() {
                        warn!("Failed to flush timed-out fusion items: {}", e);
                    }
                }

                // A small final frame can otherwise remain buffered forever
                // while the child waits for input and emits no further events.
                _ = async {
                    match recording_flush_deadline {
                        Some(deadline) => tokio::time::sleep_until(deadline.into()).await,
                        None => std::future::pending::<()>().await,
                    }
                } => {
                    if let Err(error) = session.flush_recording_if_due() {
                        warn!(%error, "Failed to flush due passthrough AHR block");
                    }
                }

                // Process PTY events
                pty_event = session.next_event() => {
                    match pty_event {
                        Some(PtyEvent::Exit { code, signaled }) => {
                            exit_observed = true;
                            handed_over = self
                                .config
                                .handover
                                .as_ref()
                                .is_some_and(|signal| signal.is_armed());
                            info!(?code, signaled, handed_over, "Process exited");
                            exit_status = ExitStatus { code, signaled };
                            if !handed_over {
                                // Capture before notifying followers or retiring the
                                // process tree: either can destroy this evidence.
                                if let Some((id, observe)) = &self.config.before_teardown {
                                    (observe.observe)(&observe.context, id);
                                }
                                // Notify followers that command has exited so they can terminate
                                // immediately rather than waiting for the socket to close.
                                if let Some(sock) = self.session_socket.as_ref() {
                                    sock.broadcast_exit(code);
                                }
                            }
                            break;
                        }
                        Some(PtyEvent::Error(err)) => {
                            error!(error = %err, "PTY error");
                        }
                        Some(pty_event) => {
                            // Track output stats for Data events and capture to buffer
                            if let PtyEvent::Data(ref data) = pty_event {
                                stats.process_data(data);
                                // Append to output buffer if provided
                                if let Some(ref buf) = self.config.output_buffer {
                                    append_to_output_buffer(
                                        buf,
                                        data,
                                        self.config.output_buffer_max_bytes,
                                    );
                                }
                            }

                            // Process PTY event through the recording pipeline
                            if let Err(e) = session.process_pty_event(pty_event.clone()) {
                                error!(error = %e, "Failed to process PTY event");
                            }

                            // Broadcast PTY events to session socket followers
                            if let Some(sock) = self.session_socket.as_ref() {
                                match &pty_event {
                                    PtyEvent::Data(data) => {
                                        sock.broadcast_data(data.clone());
                                    }
                                    PtyEvent::Resize { cols, rows } => {
                                        sock.broadcast_resize(*cols, *rows);
                                    }
                                    _ => {}
                                }
                            }
                        }
                        None => {
                            debug!("PTY event channel closed");
                            break;
                        }
                    }
                }
            }
        }

        // FM1 (passthrough): ask a coordinated native watcher to perform its
        // post-exit catch-up before finalizing the AHR. The watcher owns the feed
        // sender and closes it after its bounded drain, so channel closure is the
        // only reliable proof that no valid late event can still arrive.
        if let Some(stop) = session_event_source_stop.as_ref() {
            stop.store(true, Ordering::SeqCst);
            if let Some(notice) = &session_event_source_stop_notice {
                notice.notify_waiters();
            }
        }
        if let Some(rx) = session_event_rx.as_mut() {
            let coordinated = session_event_source_stop.is_some();
            let drain_deadline = tokio::time::Instant::now()
                + if coordinated {
                    Duration::from_secs(12)
                } else {
                    Duration::from_millis(750)
                };
            while tokio::time::Instant::now() < drain_deadline {
                let receive_timeout = if coordinated {
                    drain_deadline.saturating_duration_since(tokio::time::Instant::now())
                } else {
                    Duration::from_millis(150)
                };
                match tokio::time::timeout(receive_timeout, rx.recv()).await {
                    Ok(Some(feed)) => {
                        if let Err(e) = session.feed_session_event(
                            feed.tool_use_id.as_deref(),
                            feed.event_kind_tag,
                            feed.payload,
                            feed.expects_snapshot,
                        ) {
                            warn!(
                                "Failed to feed late native session event into fusion buffer: {}",
                                e
                            );
                        }
                    }
                    Ok(None) => break,
                    Err(_) => {
                        if coordinated {
                            warn!(
                                "Timed out waiting for native session watcher to close recorder feed"
                            );
                        }
                        break;
                    }
                }
            }
        }

        // Flush any remaining items from the fusion buffer before finalizing
        if let Err(e) = session.flush_fusion_all() {
            warn!("Failed to flush fusion buffer: {}", e);
        }

        // Finalize recording
        info!("Finalizing recording");
        let mut recording_error = None;
        let retirement = if self.config.require_confirmed_retirement {
            #[cfg(windows)]
            let descendant_scope = LocalDescendantScope::JobContained;
            #[cfg(unix)]
            let descendant_scope = if session.has_residual_tracker() {
                LocalDescendantScope::TrackedOwnedMembers
            } else {
                LocalDescendantScope::TrackerUnavailable
            };
            // Retain actual session capabilities across cleanup errors. A
            // bounded release caller must not detach/drop this owned worker.
            recording_error = loop {
                match session.retire_capture().await {
                    Ok(recording_error) => break recording_error,
                    Err(error) => {
                        warn!(%error, "Owned recording physical cleanup remains pending");
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    }
                }
            };
            anyhow::ensure!(
                exit_observed
                    || (recording_error.is_some()
                        && descendant_scope != LocalDescendantScope::TrackerUnavailable),
                "Owned command capture ended without process-exit evidence"
            );
            if let Err(error) = session.finalize().await {
                append_recording_error(
                    &mut recording_error,
                    format!("Failed to finalize retired recording: {error:#}"),
                );
            }
            RecordingRetirement::LocalCommandRetired { descendant_scope }
        } else {
            session.finalize().await.context("Failed to finalize recording")?;
            RecordingRetirement::NotRequested
        };

        Ok(RecordingResult {
            exit_status,
            stats,
            retirement,
            recording_error,
            // An armed hand-over also covers an agent that was retired rather
            // than quit (the loop ended on the shutdown request, not on the
            // agent's exit event).
            handed_over: handed_over
                || self.config.handover.as_ref().is_some_and(|signal| signal.is_armed()),
        })
    }

    /// Run the event loop for an external PTY master.
    ///
    /// This relays data between the PTY master and the session socket,
    /// handling input injection and resize events from followers.
    #[cfg(unix)]
    async fn run_external_pty(
        &mut self,
        mut reader: PtyMasterReader,
        writer: Arc<tokio::sync::Mutex<PtyMasterWriter>>,
    ) -> Result<RecordingResult> {
        info!("Starting passthrough recorder event loop (external PTY mode)");

        let mut exit_status = ExitStatus {
            code: None,
            signaled: false,
        };
        let mut stats = RecordingStats::new();
        let mut read_buf = [0u8; 4096];
        let mut inject_rx_open = true;
        let mut resize_rx_open = true;

        loop {
            trace!("External PTY event loop tick");

            // Check for shutdown signal
            if !self.running.load(Ordering::SeqCst) {
                info!("Received shutdown signal, terminating");
                break;
            }

            tokio::select! {
                _ = self.shutdown_notify.notified() => {
                    info!("Received shutdown notification, terminating external PTY relay");
                    break;
                }

                // Handle injected input from followers
                injected = self.inject_rx.recv(), if inject_rx_open => {
                    match injected {
                        Some(bytes) => {
                            debug!("Processing injected input ({} bytes)", bytes.len());
                            if let Some(gate) = &self.config.input_gate {
                                gate.note_input();
                            }
                            let mut w = writer.lock().await;
                            if let Err(e) = w.write_all(&bytes).await {
                                error!(error = %e, "Failed to write to PTY");
                            }
                            let _ = w.flush().await;
                        }
                        None => {
                            inject_rx_open = false;
                            debug!("Follower input channel closed; disabling injected-input branch");
                        }
                    }
                }

                // Handle resize events from followers
                resize = self.resize_rx.recv(), if resize_rx_open => {
                    match resize {
                        Some((cols, rows)) => {
                            debug!("Processing resize event: {}x{}", cols, rows);
                            if let Err(error) = crate::validate_terminal_dimensions(cols, rows) {
                                warn!(%error, "Ignoring invalid follower PTY resize");
                                continue;
                            }
                            if let Err(e) = reader.resize(cols, rows) {
                                error!(error = %e, "Failed to resize PTY");
                            }
                            // Broadcast resize to other followers
                            if let Some(sock) = self.session_socket.as_ref() {
                                sock.broadcast_resize(cols, rows);
                            }
                        }
                        None => {
                            resize_rx_open = false;
                            debug!("Follower resize channel closed; disabling resize branch");
                        }
                    }
                }

                // Read from PTY master
                read_result = reader.read(&mut read_buf) => {
                    match read_result {
                        Ok(0) => {
                            // EOF - remote process likely exited
                            info!("PTY master EOF, process exited");
                            // We don't know the exact exit code from just EOF
                            exit_status = ExitStatus {
                                code: None,
                                signaled: false,
                            };
                            if let Some(sock) = self.session_socket.as_ref() {
                                sock.broadcast_exit(None);
                            }
                            break;
                        }
                        Ok(n) => {
                            let data = read_buf[..n].to_vec();
                            trace!(bytes = n, "Read from external PTY");

                            // Track output stats and capture to buffer
                            stats.process_data(&data);
                            if let Some(ref buf) = self.config.output_buffer {
                                append_to_output_buffer(
                                    buf,
                                    &data,
                                    self.config.output_buffer_max_bytes,
                                );
                            }

                            // Broadcast to session socket followers
                            if let Some(sock) = self.session_socket.as_ref() {
                                sock.broadcast_data(data);
                            }
                        }
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                            wait_before_external_pty_retry().await;
                        }
                        Err(e) => {
                            error!(error = %e, "PTY read error");
                            exit_status = ExitStatus {
                                code: None,
                                signaled: false,
                            };
                            if let Some(sock) = self.session_socket.as_ref() {
                                sock.broadcast_exit(None);
                            }
                            break;
                        }
                    }
                }
            }
        }

        Ok(RecordingResult {
            exit_status,
            stats,
            retirement: RecordingRetirement::NotRequested,
            recording_error: None,
            handed_over: false,
        })
    }

    /// Run the event loop for a *remote* command-exec source (M3, §4.5).
    ///
    /// This is the network generalization of [`run_spawned`]: the
    /// `RecordingSession` is fed `PtyEvent`s by the background reader task that
    /// decodes the remote `TaskManagerMessage` stream, so the `.ahr` writing,
    /// fusion buffering, broadcast-to-followers, and finalize paths are
    /// identical to a local spawned run. The only difference is the
    /// `inject_rx`/`resize_rx` back-channel: instead of writing to a local PTY
    /// master, follower keystrokes become `TaskManagerMessage::InjectInput`
    /// frames and resize requests become `TaskManagerMessage::PtyResize` frames
    /// written back to the remote command-exec service, which applies them to
    /// the remote PTY.
    ///
    /// [`run_spawned`]: PassthroughRecorder::run_spawned
    async fn run_remote_pty(
        &mut self,
        mut session: RecordingSession,
        remote_writer: Arc<tokio::sync::Mutex<Box<dyn AsyncWrite + Unpin + Send>>>,
        reader_task: tokio::task::JoinHandle<()>,
    ) -> Result<RecordingResult> {
        info!("Starting passthrough recorder event loop (remote command-exec mode)");

        let mut exit_status = ExitStatus {
            code: None,
            signaled: false,
        };
        let mut stats = RecordingStats::new();
        let mut inject_rx_open = true;
        let mut resize_rx_open = true;
        let mut shutdown_requested = false;
        let mut command_exit_observed = false;
        let event_loop_result = loop {
            trace!("Remote recorder event loop tick");

            if !self.running.load(Ordering::SeqCst) && !shutdown_requested {
                info!("Received shutdown signal, terminating remote recording");
                match Self::request_remote_shutdown(&remote_writer).await {
                    Ok(()) => shutdown_requested = true,
                    Err(error) => break Err(error),
                }
            }

            let recording_flush_deadline = session.recording_flush_deadline();
            tokio::select! {
                _ = self.shutdown_notify.notified(), if !shutdown_requested => {
                    info!("Received shutdown notification, terminating remote recording");
                    match Self::request_remote_shutdown(&remote_writer).await {
                        Ok(()) => shutdown_requested = true,
                        Err(error) => break Err(error),
                    }
                }

                // Forward follower-injected input to the remote PTY.
                injected = self.inject_rx.recv(), if inject_rx_open && !shutdown_requested => {
                    match injected {
                        Some(bytes) => {
                            debug!("Forwarding {} bytes of injected input to remote PTY", bytes.len());
                            if let Some(gate) = &self.config.input_gate {
                                gate.note_input();
                            }
                            let mut w = remote_writer.lock().await;
                            if let Err(e) = TaskManagerMessage::InjectInput(bytes).write_to(&mut *w).await {
                                error!(error = %e, "Failed to forward injected input to remote PTY");
                            }
                        }
                        None => {
                            inject_rx_open = false;
                            debug!("Remote follower input channel closed; disabling branch");
                        }
                    }
                }

                // Forward follower resize requests to the remote PTY.
                resize = self.resize_rx.recv(), if resize_rx_open && !shutdown_requested => {
                    match resize {
                        Some((cols, rows)) => {
                            debug!("Forwarding resize {}x{} to remote PTY", cols, rows);
                            if let Err(error) = crate::validate_terminal_dimensions(cols, rows) {
                                warn!(%error, "Ignoring invalid remote follower PTY resize");
                                continue;
                            }
                            let mut w = remote_writer.lock().await;
                            if let Err(e) = TaskManagerMessage::PtyResize((cols, rows))
                                .write_to(&mut *w)
                                .await
                            {
                                error!(error = %e, "Failed to forward resize to remote PTY");
                            }
                        }
                        None => {
                            resize_rx_open = false;
                            debug!("Remote follower resize channel closed; disabling branch");
                        }
                    }
                }

                _ = async {
                    match recording_flush_deadline {
                        Some(deadline) => tokio::time::sleep_until(deadline.into()).await,
                        None => std::future::pending::<()>().await,
                    }
                } => {
                    if let Err(error) = session.flush_recording_if_due() {
                        warn!(%error, "Failed to flush due remote AHR block");
                    }
                }

                // Process PtyEvents fed by the remote reader task.
                pty_event = session.next_event() => {
                    match pty_event {
                        Some(PtyEvent::Exit { code, signaled }) => {
                            // An explicit wire PtyExit — including the
                            // `u32::MAX` "status unknown" encoding — is
                            // root-command exit evidence. Transport EOF is not.
                            command_exit_observed = true;
                            info!(?code, "Remote process exited");
                            exit_status = ExitStatus { code, signaled };
                            if let Some(sock) = self.session_socket.as_ref() {
                                sock.broadcast_exit(code);
                            }
                            break Ok(());
                        }
                        Some(PtyEvent::Error(err)) => {
                            if !self.config.require_confirmed_retirement {
                                break Err(anyhow::anyhow!("Remote PTY error: {err}"));
                            }
                            // Strict remote owners report the transport failure
                            // as unconfirmed retirement rather than as a fatal
                            // recorder error; the legacy path keeps erroring so
                            // a stream close is never mistaken for a child exit.
                            error!(error = %err, "Remote PTY error");
                        }
                        Some(pty_event) => {
                            if let PtyEvent::Data(ref data) = pty_event {
                                stats.process_data(data);
                                if let Some(ref buf) = self.config.output_buffer {
                                    if let Ok(mut buf_guard) = buf.lock() {
                                        buf_guard.extend_from_slice(data);
                                    }
                                }
                            }

                            if let Err(e) = session.process_pty_event(pty_event.clone()) {
                                error!(error = %e, "Failed to process remote PTY event");
                            }

                            if let Some(sock) = self.session_socket.as_ref() {
                                match &pty_event {
                                    PtyEvent::Data(data) => sock.broadcast_data(data.clone()),
                                    PtyEvent::Resize { cols, rows } => {
                                        sock.broadcast_resize(*cols, *rows)
                                    }
                                    _ => {}
                                }
                            }
                        }
                        None => {
                            if self.config.require_confirmed_retirement {
                                debug!("Remote PTY event channel closed");
                                break Ok(());
                            }
                            break Err(anyhow::anyhow!(
                                "Remote PTY event channel closed before PtyExit"
                            ));
                        }
                    }
                }
            }
        };

        // The reader task exits on stream EOF / after PtyExit; make sure it is
        // not left running.
        reader_task.abort();
        if let Err(error) = reader_task.await {
            if !error.is_cancelled() {
                warn!(%error, "Remote PTY reader task failed while joining shutdown");
            }
        }

        if let Err(e) = session.flush_fusion_all() {
            warn!("Failed to flush fusion buffer: {}", e);
        }

        info!("Finalizing remote recording");
        if self.config.require_confirmed_retirement {
            while let Err(error) = session.retire_capture().await {
                warn!(%error, "Remote recording capture retirement remains unconfirmed");
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
        let finalize_result =
            session.finalize().await.context("Failed to finalize remote recording");

        event_loop_result?;
        finalize_result?;

        Ok(RecordingResult {
            exit_status,
            stats,
            // Remote root exit is not remote tree/assignment retirement, so this
            // never permits command release regardless of the observed frame.
            retirement: RecordingRetirement::RemoteUnconfirmed {
                command_exit_observed,
            },
            recording_error: None,
            handed_over: false,
        })
    }

    async fn request_remote_shutdown(
        remote_writer: &Arc<tokio::sync::Mutex<Box<dyn AsyncWrite + Unpin + Send>>>,
    ) -> Result<()> {
        let mut writer = remote_writer.lock().await;
        TaskManagerMessage::Signal(libc::SIGTERM as u32)
            .write_to(&mut *writer)
            .await
            .context("Failed to send shutdown signal to remote command-exec service")
    }

    /// Request graceful shutdown of the recorder
    pub fn shutdown(&self) {
        self.shutdown_handle().shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::screen_snapshot::ScreenModel;
    use crate::{RECORDED_CHILD_DEFAULT_RUST_BACKTRACE, RECORDED_CHILD_DEFAULT_RUST_LOG};
    use std::io::Write as _;

    fn invalid_config(temp: &tempfile::TempDir, cols: u16, rows: u16) -> PassthroughRecorderConfig {
        PassthroughRecorderConfig {
            command: "sh".to_string(),
            args: vec![
                "-c".to_string(),
                "touch \"$AH_ZERO_SIZE_MARKER\"".to_string(),
            ],
            env_vars: vec![(
                "AH_ZERO_SIZE_MARKER".to_string(),
                temp.path().join("child-started").to_string_lossy().into_owned(),
            )],
            session_socket_path: Some(temp.path().join("session.sock")),
            pty_cols: cols,
            pty_rows: rows,
            out_file: Some(temp.path().join("events.ahr")),
            ..Default::default()
        }
    }

    fn assert_invalid_config_has_no_side_effects(temp: &tempfile::TempDir) {
        for name in ["child-started", "session.sock", "events.ahr"] {
            assert!(
                !temp.path().join(name).exists(),
                "invalid recorder configuration created {name}"
            );
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn start_rejects_zero_dimensions_before_side_effects() {
        let mut log = TestLog::new("start-rejects-zero-dimensions-before-side-effects");
        let temp = tempfile::tempdir().expect("create local recorder validation fixture");
        let error = match PassthroughRecorder::start(invalid_config(&temp, 0, 40)).await {
            Ok(_) => panic!("zero-width passthrough configuration must fail"),
            Err(error) => error,
        };
        log.record(format!("error={error:#}"));
        log.record(format!("fixture={}", temp.path().display()));

        assert_eq!(
            error.to_string(),
            "invalid terminal dimensions 0x40: columns must be greater than zero"
        );
        assert_invalid_config_has_no_side_effects(&temp);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn external_pty_rejects_zero_dimensions_before_side_effects() {
        let mut log = TestLog::new("external-pty-rejects-zero-dimensions-before-side-effects");
        let temp = tempfile::tempdir().expect("create external recorder validation fixture");
        let pair = crate::create_pty_pair(80, 24).expect("create valid external PTY fixture");
        let master =
            crate::PtyMasterHandle::from_owned_fd(pair.master).expect("wrap external PTY master");
        let error =
            match PassthroughRecorder::from_pty_master(master, invalid_config(&temp, 120, 0)).await
            {
                Ok(_) => panic!("zero-height external PTY configuration must fail"),
                Err(error) => error,
            };
        log.record(format!("error={error:#}"));
        log.record(format!("fixture={}", temp.path().display()));

        assert_eq!(
            error.to_string(),
            "invalid terminal dimensions 120x0: rows must be greater than zero"
        );
        assert_invalid_config_has_no_side_effects(&temp);
    }

    #[tokio::test]
    async fn remote_command_rejects_zero_dimensions_before_request_or_side_effects() {
        use tokio::io::AsyncReadExt as _;

        let mut log = TestLog::new("remote-command-rejects-zero-dimensions-before-side-effects");
        let temp = tempfile::tempdir().expect("create remote recorder validation fixture");
        let (client, mut server) = tokio::io::duplex(1024);
        let error = match PassthroughRecorder::from_remote_command_exec(
            client,
            invalid_config(&temp, 0, 0),
        )
        .await
        {
            Ok(_) => panic!("zero-sized remote PTY configuration must fail"),
            Err(error) => error,
        };
        let mut request_bytes = Vec::new();
        server
            .read_to_end(&mut request_bytes)
            .await
            .expect("read closed mock remote stream");
        log.record(format!("error={error:#}"));
        log.record(format!("request_bytes={request_bytes:?}"));
        log.record(format!("fixture={}", temp.path().display()));

        assert_eq!(
            error.to_string(),
            "invalid terminal dimensions 0x0: columns and rows must both be greater than zero"
        );
        assert!(
            request_bytes.is_empty(),
            "invalid remote configuration sent a spawn request"
        );
        assert_invalid_config_has_no_side_effects(&temp);
    }

    #[tokio::test]
    async fn remote_shutdown_waits_for_explicit_exit_and_final_output() {
        let mut log = TestLog::new("remote-shutdown-waits-for-explicit-exit");
        let (client, mut server) = tokio::io::duplex(4096);
        let server_task = tokio::spawn(async move {
            let request = SpawnRequest::read_from(&mut server).await.expect("read spawn request");
            SpawnAck::ok(4242).write_to(&mut server).await.expect("write spawn ack");

            let signal =
                TaskManagerMessage::read_from(&mut server).await.expect("read shutdown signal");
            let signal = match signal {
                TaskManagerMessage::Signal(signal) => signal,
                other => panic!("expected shutdown signal, got {other:?}"),
            };

            // Output and the explicit exit arrive only after the daemon has
            // consumed the signal. Returning from `run()` before these frames
            // would falsely confirm remote termination and lose final output.
            TaskManagerMessage::PtyData(b"final remote output\n".to_vec())
                .write_to(&mut server)
                .await
                .expect("write final remote output");
            TaskManagerMessage::PtyExit(143)
                .write_to(&mut server)
                .await
                .expect("write remote exit");
            (request, signal)
        });

        let output = Arc::new(std::sync::Mutex::new(Vec::new()));
        let config = PassthroughRecorderConfig {
            command: "remote-command".to_string(),
            args: vec!["argument".to_string()],
            output_buffer: Some(Arc::clone(&output)),
            session_socket_grace_period_ms: 0,
            ..Default::default()
        };
        let mut recorder = PassthroughRecorder::from_remote_command_exec(client, config)
            .await
            .expect("start mock remote recorder");
        let shutdown = recorder.shutdown_handle();

        // Exercise the stored-notification path: shutdown can race ahead of the
        // recorder event loop and must still result in exactly one remote signal.
        shutdown.shutdown();
        let result = recorder.run().await.expect("run remote recorder to explicit exit");
        let (request, signal) = server_task.await.expect("mock remote server task");
        let captured = output.lock().expect("lock output buffer").clone();
        log.record(format!("request={request:?}"));
        log.record(format!("signal={signal}"));
        log.record(format!("result={result:?}"));
        log.record(format!("captured={captured:?}"));

        assert_eq!(signal, libc::SIGTERM as u32);
        assert_eq!(result.exit_status.code, Some(143));
        assert_eq!(result.stats.total_output_bytes, captured.len());
        assert_eq!(captured, b"final remote output\n");
    }

    #[tokio::test]
    async fn remote_shutdown_rejects_stream_close_without_exit() {
        let mut log = TestLog::new("remote-shutdown-rejects-close-without-exit");
        let (client, mut server) = tokio::io::duplex(4096);
        let server_task = tokio::spawn(async move {
            let _request = SpawnRequest::read_from(&mut server).await.expect("read spawn request");
            SpawnAck::ok(4242).write_to(&mut server).await.expect("write spawn ack");
            let signal =
                TaskManagerMessage::read_from(&mut server).await.expect("read shutdown signal");
            drop(server);
            signal
        });

        let config = PassthroughRecorderConfig {
            command: "remote-command".to_string(),
            session_socket_grace_period_ms: 0,
            ..Default::default()
        };
        let mut recorder = PassthroughRecorder::from_remote_command_exec(client, config)
            .await
            .expect("start mock remote recorder");
        recorder.shutdown();
        let error = recorder
            .run()
            .await
            .expect_err("stream close without PtyExit must not confirm shutdown");
        let signal = server_task.await.expect("mock remote server task");
        log.record(format!("signal={signal:?}"));
        log.record(format!("error={error:#}"));

        assert!(matches!(signal, TaskManagerMessage::Signal(_)));
        assert!(
            error.to_string().contains("closed before PtyExit"),
            "unexpected remote shutdown error: {error:#}"
        );
    }

    /// Wire/component coverage, NOT an agent/daemon integration test. The
    /// actual decoder must distinguish an explicit unknown exit from EOF,
    /// and neither legacy message may acknowledge remote resource retirement.
    #[tokio::test]
    async fn test_remote_retirement_distinguishes_exit_unknown_from_eof() {
        let mut log = TestLog::new("remote-retirement-evidence");
        for exit_frame in [Some(0), Some(u32::MAX), None] {
            let (client, mut peer) = tokio::io::duplex(4096);
            let serve = async move {
                let request =
                    SpawnRequest::read_from(&mut peer).await.expect("read real decoder request");
                assert_eq!(request.program(), "wire-component-only");
                SpawnAck::ok(42).write_to(&mut peer).await.expect("write protocol ack");
                TaskManagerMessage::PtyData(b"preserved-output\n".to_vec())
                    .write_to(&mut peer)
                    .await
                    .expect("write data");
                if let Some(code) = exit_frame {
                    TaskManagerMessage::PtyExit(code)
                        .write_to(&mut peer)
                        .await
                        .expect("write explicit exit");
                }
            };
            let run = async {
                let output = Arc::new(std::sync::Mutex::new(Vec::new()));
                let mut recorder = PassthroughRecorder::from_remote_command_exec(
                    client,
                    PassthroughRecorderConfig {
                        command: "wire-component-only".into(),
                        require_confirmed_retirement: true,
                        output_buffer: Some(output.clone()),
                        session_socket_grace_period_ms: 0,
                        ..Default::default()
                    },
                )
                .await
                .expect("start real remote recorder decoder");
                let result = recorder.run().await.expect("join real recorder tasks");
                (result, output)
            };
            let ((), (result, output)) =
                tokio::time::timeout(Duration::from_secs(5), async { tokio::join!(serve, run) })
                    .await
                    .expect("wire fixture must finish");
            log.record(format!(
                "wire={exit_frame:?} evidence={:?} output={:?}",
                result.retirement,
                output.lock().unwrap()
            ));
            assert_eq!(
                result.exit_status.code,
                exit_frame.filter(|code| *code != u32::MAX)
            );
            assert_eq!(
                result.retirement,
                RecordingRetirement::RemoteUnconfirmed {
                    command_exit_observed: exit_frame.is_some()
                }
            );
            assert!(!result.retirement.permits_command_release());
            assert_eq!(&*output.lock().unwrap(), b"preserved-output\n");
        }
    }

    #[test]
    fn test_recording_retirement_does_not_promote_missing_tracker() {
        let mut log = TestLog::new("qualified-local-retirement");
        for (scope, accepted) in [
            (LocalDescendantScope::JobContained, true),
            (LocalDescendantScope::TrackedOwnedMembers, true),
            (LocalDescendantScope::TrackerUnavailable, false),
        ] {
            let evidence = RecordingRetirement::LocalCommandRetired {
                descendant_scope: scope,
            };
            log.record(format!(
                "scope={scope:?}, ACP command release={accepted}, supervisor discharge never implied"
            ));
            assert_eq!(evidence.permits_command_release(), accepted);
        }
        assert!(!RecordingRetirement::NotRequested.permits_command_release());
    }

    /// Actual strict piped processes/readers/Job, with a fault injected only in
    /// the capture coordinator. This is component fault coverage, not a vendor
    /// agent or daemon integration test.
    #[cfg(windows)]
    #[tokio::test]
    async fn test_owned_capture_failure_retires_real_command_without_phantom_worker() {
        let mut log = TestLog::new("owned-capture-failure");
        for before_retirement in [true, false] {
            let temp = tempfile::tempdir().unwrap();
            let marker = temp.path().join("ready.pid");
            let script = "import os,sys,threading\nwith open(sys.argv[1], 'w') as f: f.write(str(os.getpid()))\nprint('CAPTURE_WORKLOAD_READY',flush=True)\nthreading.Event().wait()";
            let mut recorder = PassthroughRecorder::start(PassthroughRecorderConfig {
                command: "python.exe".into(),
                args: vec![
                    "-u".into(),
                    "-c".into(),
                    script.into(),
                    marker.to_string_lossy().into_owned(),
                ],
                require_confirmed_retirement: true,
                test_capture_failure_before_retirement: Some(before_retirement),
                session_socket_grace_period_ms: 0,
                ..Default::default()
            })
            .await
            .expect("start actual owned command");
            let _cleanup = OwnedRecorderTestCleanup::new(&recorder);
            let ready = tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    if let Ok(pid) = std::fs::read_to_string(&marker) {
                        if let Ok(pid) = pid.parse::<u32>() {
                            break pid;
                        }
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await;
            let was_alive = ready.as_ref().is_ok_and(|pid| {
                sysinfo::System::new_all().process(sysinfo::Pid::from_u32(*pid)).is_some()
            });
            // Before-retirement failure receives NO external stop: the recorder
            // itself must detect its dead capture worker and retire the child.
            if !before_retirement || ready.is_err() {
                recorder.shutdown();
            }
            let result = tokio::time::timeout(Duration::from_secs(10), recorder.run()).await;
            log.record(format!(
                "before={before_retirement} readiness={ready:?}, alive={was_alive}, result={result:?}"
            ));
            // Exact Job/reader retirement is the decisive production proof;
            // PID observation corroborates that this exercised a real workload.
            let result = result
                .expect("capture failure must not create a phantom worker")
                .expect("physical cleanup should finish");
            assert!(was_alive);
            assert!(result.retirement.permits_command_release());
            assert!(
                result.recording_error.is_some(),
                "recording failure must remain visible"
            );
            let pid = ready.unwrap();
            assert!(sysinfo::System::new_all().process(sysinfo::Pid::from_u32(pid)).is_none());
        }
    }

    /// Actual recorder-run retirement must close real IPC followers even when
    /// another task panics, keeping the diagnostic separate from cleanup proof.
    #[tokio::test]
    async fn test_session_socket_retirement_drains_followers_after_task_failure() {
        use tokio::io::AsyncReadExt as _;
        let mut log = TestLog::new("session-socket-retirement");
        let temp = tempfile::Builder::new().prefix("ahsf-").tempdir().unwrap();
        let path = temp.path().join("f.sock");
        let mut recorder = PassthroughRecorder::start(PassthroughRecorderConfig {
            session_socket_path: Some(path.clone()),
            ..owned_test_config()
        })
        .await
        .expect("start actual recorder and IPC acceptor");
        let _cleanup = OwnedRecorderTestCleanup::new(&recorder);
        let mut follower = ah_ipc::connect(&path).await.expect("connect actual follower");
        let socket = recorder.session_socket.as_mut().expect("actual session socket");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while socket.followers.lock().await.is_empty() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "follower not accepted"
            );
            tokio::task::yield_now().await;
        }
        socket
            .followers
            .lock()
            .await
            .spawn(async { panic!("intentional owned follower task failure") });
        tokio::task::yield_now().await;
        let mut later_follower = ah_ipc::connect(&path).await.expect("connect later follower");
        let reaped = tokio::time::timeout(Duration::from_secs(5), async {
            while socket.follower_errors.lock().unwrap().is_none() {
                tokio::task::yield_now().await;
            }
        })
        .await;
        socket
            .followers
            .lock()
            .await
            .spawn(async { panic!("intentional final follower task failure") });
        tokio::task::yield_now().await;
        recorder.shutdown();
        let result = tokio::time::timeout(Duration::from_secs(10), recorder.run()).await;
        let mut remaining = Vec::new();
        let eof =
            tokio::time::timeout(Duration::from_secs(5), follower.read_to_end(&mut remaining))
                .await;
        let mut later_remaining = Vec::new();
        let later_eof = tokio::time::timeout(
            Duration::from_secs(5),
            later_follower.read_to_end(&mut later_remaining),
        )
        .await;
        log.record(format!(
            "shutdown={result:?}, reaped={reaped:?}, follower_eof={eof:?}, later_eof={later_eof:?}, bytes={remaining:?}, later_bytes={later_remaining:?}"
        ));
        let result = result.expect("retirement deadline").expect("retired command keeps its proof");
        assert!(result.retirement.permits_command_release());
        assert!(
            reaped.is_ok(),
            "later accept must reap the first failed task"
        );
        assert!(
            result
                .recording_error
                .as_deref()
                .is_some_and(|error| error.contains("intentional owned follower task failure")),
            "owned task panic must be reported separately"
        );
        assert!(
            result
                .recording_error
                .as_deref()
                .is_some_and(|error| error.contains("intentional final follower task failure"))
        );
        eof.expect("follower must close").expect("read actual follower EOF");
        later_eof.expect("later follower must close").expect("read later follower EOF");
        let socket = recorder.session_socket.as_ref().unwrap();
        assert!(socket.handle.is_none());
        assert!(socket.followers.lock().await.is_empty());
        assert!(!path.exists());
    }

    /// Without confirmed retirement, the session socket's followers still
    /// read EOF once `run()` returns, while the recorder value is alive. A
    /// follower that does not (the headless control bridge) holds up the
    /// caller's shutdown for its whole bound
    /// (`issues/2026-11-08-the-passthrough-claude-recorder-does-not-exit-within-15-s-of-its-agent.org`).
    #[tokio::test]
    async fn test_followers_read_eof_when_run_returns_without_confirmed_retirement() {
        use tokio::io::AsyncReadExt as _;
        let mut log = TestLog::new("session-socket-followers-eof-on-run-return");
        let temp = tempfile::Builder::new().prefix("ahse-").tempdir().unwrap();
        let path = temp.path().join("f.sock");
        let mut recorder = PassthroughRecorder::start(PassthroughRecorderConfig {
            command: if cfg!(windows) {
                "python.exe"
            } else {
                "python3"
            }
            .into(),
            // The agent waits for the follower to be accepted, then exits.
            args: vec![
                "-u".into(),
                "-c".into(),
                "import sys; print('READY', flush=True); sys.stdin.readline()".into(),
            ],
            session_socket_path: Some(path.clone()),
            require_confirmed_retirement: false,
            session_socket_grace_period_ms: 0,
            ..Default::default()
        })
        .await
        .expect("start recorder with a session socket");
        let _cleanup = OwnedRecorderTestCleanup::new(&recorder);
        let mut follower = ah_ipc::connect(&path).await.expect("connect follower");
        let socket = recorder.session_socket.as_ref().expect("session socket");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while socket.followers.lock().await.is_empty() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "follower not accepted"
            );
            tokio::task::yield_now().await;
        }
        recorder.shutdown();
        let result = tokio::time::timeout(Duration::from_secs(10), recorder.run()).await;
        // The recorder value is still alive here: its followers must not
        // depend on its drop to see the end of the session.
        let mut remaining = Vec::new();
        let eof =
            tokio::time::timeout(Duration::from_secs(3), follower.read_to_end(&mut remaining))
                .await;
        log.record(format!(
            "run={result:?}, follower_eof={eof:?}, bytes={}",
            remaining.len()
        ));
        result.expect("run returns after shutdown").expect("run succeeds");
        eof.expect("the follower reads EOF once run() returns")
            .expect("read follower EOF");
        let socket = recorder.session_socket.as_ref().expect("session socket");
        assert!(socket.followers.lock().await.is_empty());
        assert!(!path.exists());
    }

    fn owned_test_config() -> PassthroughRecorderConfig {
        PassthroughRecorderConfig {
            command: if cfg!(windows) {
                "python.exe"
            } else {
                "python3"
            }
            .into(),
            args: vec![
                "-u".into(),
                "-c".into(),
                "import threading; print('OWNED_READY',flush=True); threading.Event().wait()"
                    .into(),
            ],
            require_confirmed_retirement: true,
            session_socket_grace_period_ms: 0,
            ..Default::default()
        }
    }

    /// Observes the real stream's EOF without replacing its bytes or behavior.
    struct EofWitness {
        stream: tokio::io::DuplexStream,
        eof: Arc<Notify>,
    }

    impl AsyncRead for EofWitness {
        fn poll_read(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
            buf: &mut tokio::io::ReadBuf<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            let before = buf.filled().len();
            let capacity = buf.remaining();
            let result = std::pin::Pin::new(&mut self.stream).poll_read(cx, buf);
            if capacity > 0
                && matches!(result, std::task::Poll::Ready(Ok(())))
                && buf.filled().len() == before
            {
                self.eof.notify_one();
            }
            result
        }
    }

    impl AsyncWrite for EofWitness {
        fn poll_write(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
            bytes: &[u8],
        ) -> std::task::Poll<std::io::Result<usize>> {
            std::pin::Pin::new(&mut self.stream).poll_write(cx, bytes)
        }
        fn poll_flush(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::pin::Pin::new(&mut self.stream).poll_flush(cx)
        }
        fn poll_shutdown(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::pin::Pin::new(&mut self.stream).poll_shutdown(cx)
        }
    }

    /// Push one PTY output chunk as `SessionSocket::broadcast_data` does: into
    /// the terminal model and into the retained frames.
    fn push_output(backlog: &Mutex<SessionBacklog>, data: &[u8]) {
        let framed = TaskManagerMessage::PtyData(data.to_vec()).to_length_prefixed_bytes();
        let mut bg = backlog.lock().unwrap();
        bg.record_output(data);
        bg.push(framed, data.len());
    }

    fn follower_hub(backlog: Arc<Mutex<SessionBacklog>>) -> Arc<SessionHub> {
        let (tx, _) = broadcast::channel(16);
        let (inject_tx, _inject_rx) = mpsc::unbounded_channel();
        let (resize_tx, _resize_rx) = mpsc::unbounded_channel();
        Arc::new(SessionHub {
            tx,
            backlog,
            inject_tx,
            resize_tx,
            send_timeout_ms: 1000,
        })
    }

    /// Every server frame that arrives within `wait`.
    async fn drain_frames<S>(stream: &mut S, wait: Duration) -> Vec<ServerToFollower>
    where
        S: tokio::io::AsyncRead + Unpin,
    {
        let mut frames = Vec::new();
        while let Ok(Ok(frame)) =
            tokio::time::timeout(wait, ServerToFollower::read_from(stream)).await
        {
            frames.push(frame);
        }
        frames
    }

    /// A model of 80x24 fed the PTY output a follower received, as a viewer's
    /// own screen model is.
    fn replay(frames: &[ServerToFollower]) -> ScreenModel {
        let mut model = ScreenModel::new(80, 24);
        for frame in frames {
            if let ServerToFollower::PtyData(bytes) = frame {
                model.process(bytes);
            }
        }
        model
    }

    /// A viewer that asks for the screen is sent the recorder's terminal model,
    /// not the retained frames: the agent hid its cursor before a filler that
    /// evicted that sequence, and the late viewer must still see it hidden.
    #[tokio::test]
    async fn screen_follower_is_sent_the_model_not_the_retained_frames() {
        use tokio::io::AsyncWriteExt as _;
        let backlog = Arc::new(Mutex::new(SessionBacklog::with_screen(2, 1 << 20, 80, 24)));
        push_output(&backlog, b"\x1b[?25l");
        for _ in 0..4 {
            push_output(&backlog, b"filler line\r\n");
        }
        let (server, mut follower) = tokio::io::duplex(1 << 16);
        let served = tokio::spawn(serve_follower(server, follower_hub(backlog)));
        follower
            .write_all(&FollowerToServer::RequestScreenBacklog.to_length_prefixed_bytes())
            .await
            .expect("write the request");
        let frames = drain_frames(&mut follower, Duration::from_millis(300)).await;
        served.abort();
        let model = replay(&frames);
        assert!(
            model.screen().hide_cursor(),
            "a late screen follower must get the hidden cursor ({} frames received)",
            frames.len()
        );
    }

    /// A follower that asks for no screen still gets the retained frames it
    /// always got: the floor first, then the backlog as it stands.
    #[tokio::test]
    async fn plain_follower_still_gets_retained_frames() {
        let backlog = Arc::new(Mutex::new(SessionBacklog::with_screen(2, 1 << 20, 80, 24)));
        push_output(&backlog, b"\x1b[?25l");
        for _ in 0..4 {
            push_output(&backlog, b"filler line\r\n");
        }
        let expected = backlog.lock().unwrap().snapshot();
        let (server, mut follower) = tokio::io::duplex(1 << 16);
        let served = tokio::spawn(serve_follower(server, follower_hub(backlog)));
        let frames = drain_frames(&mut follower, Duration::from_millis(300)).await;
        served.abort();
        assert!(matches!(
            frames.first(),
            Some(ServerToFollower::BacklogFloor { .. })
        ));
        let retained: Vec<Vec<u8>> = frames
            .iter()
            .filter(|frame| !matches!(frame, ServerToFollower::BacklogFloor { .. }))
            .map(ServerToFollower::to_length_prefixed_bytes)
            .collect();
        assert_eq!(retained, expected);
    }

    /// A screen follower that falls behind the broadcast is repainted from the
    /// model, not evicted: a viewer behind a slow terminal keeps its session.
    #[tokio::test]
    async fn lagging_screen_follower_is_repainted_not_evicted() {
        use tokio::io::AsyncWriteExt as _;
        let backlog = Arc::new(Mutex::new(SessionBacklog::with_screen(
            1024,
            1 << 20,
            80,
            24,
        )));
        // A broadcast of four frames, so the follower lags quickly.
        let (tx, _) = broadcast::channel(4);
        let (inject_tx, _inject_rx) = mpsc::unbounded_channel();
        let (resize_tx, _resize_rx) = mpsc::unbounded_channel();
        let hub = Arc::new(SessionHub {
            tx: tx.clone(),
            backlog: backlog.clone(),
            inject_tx,
            resize_tx,
            send_timeout_ms: 5_000,
        });
        // A small pipe: the writer blocks as soon as the follower stops reading.
        let (server, mut follower) = tokio::io::duplex(256);
        let served = tokio::spawn(serve_follower(server, hub));
        follower
            .write_all(&FollowerToServer::RequestScreenBacklog.to_length_prefixed_bytes())
            .await
            .expect("write the request");
        let first = drain_frames(&mut follower, Duration::from_millis(300)).await;
        assert!(!first.is_empty(), "the follower got its snapshot");

        // The follower reads nothing while fifty frames go past a broadcast of
        // four: its subscription lags.
        for i in 0..50 {
            publish_follower_frame(
                &backlog,
                &tx,
                &TaskManagerMessage::PtyData(format!("line-{i}\r\n").into_bytes()),
            );
        }
        let mut frames = drain_frames(&mut follower, Duration::from_millis(500)).await;
        publish_follower_frame(
            &backlog,
            &tx,
            &TaskManagerMessage::PtyData(b"after-the-lag\r\n".to_vec()),
        );
        frames.extend(drain_frames(&mut follower, Duration::from_millis(500)).await);
        served.abort();
        let contents = replay(&frames).screen().contents();
        assert!(
            contents.contains("line-49"),
            "the lagged follower must be repainted with the current screen:\n{contents}"
        );
        assert!(
            contents.contains("after-the-lag"),
            "the lagged follower must still receive live output:\n{contents}"
        );
    }

    /// The snapshot carries the terminal's size as the recorder knows it now,
    /// so a viewer that attaches after a resize paints the grid the agent has.
    #[tokio::test]
    async fn snapshot_follows_a_resize() {
        use tokio::io::AsyncWriteExt as _;
        let backlog = Arc::new(Mutex::new(SessionBacklog::with_screen(16, 1 << 20, 80, 24)));
        push_output(&backlog, b"before\r\n");
        backlog.lock().unwrap().record_resize(100, 30);
        push_output(&backlog, b"after\r\n");
        let (server, mut follower) = tokio::io::duplex(1 << 16);
        let served = tokio::spawn(serve_follower(server, follower_hub(backlog)));
        follower
            .write_all(&FollowerToServer::RequestScreenBacklog.to_length_prefixed_bytes())
            .await
            .expect("write the request");
        let frames = drain_frames(&mut follower, Duration::from_millis(300)).await;
        served.abort();
        let size = frames.iter().find_map(|frame| match frame {
            ServerToFollower::Resize { cols, rows } => Some((*cols, *rows)),
            _ => None,
        });
        assert_eq!(
            size,
            Some((100, 30)),
            "the snapshot must start with the resize"
        );
    }

    /// One 20x6 screen of the cases where the vt100 fork follows tmux and
    /// upstream vt100 does not (`specs/ah-agent-record.md` § 7.2, "Where the
    /// parser follows xterm"): a cursor up after a last-column character, a
    /// character with VS16, an emoji ZWJ sequence and an IND.
    const FORK_CASES: &str = "\x1b[2;1Habcdefghijklmnopqrst\x1b[AX\
        \x1b[3;1H\u{26a0}\u{fe0f}Y\
        \x1b[4;1H\u{2764}\u{fe0f}\u{200d}\u{1f525}W\
        \x1b[5;1Hp\x1bDq";

    /// The cells tmux 3.6a lays [`FORK_CASES`] out in, as (row, column,
    /// contents, two columns wide), measured in a detached 20x6 session
    /// written with `stty -opost`; its cursor ends at row 5, column 2.
    fn tmux_layout_of_fork_cases() -> Vec<(u16, u16, String, bool)> {
        let mut cells = vec![(0, 19, "X".to_string(), false)];
        cells.extend(('a'..='t').zip(0..).map(|(c, col)| (1, col, c.to_string(), false)));
        cells.extend([
            (2, 0, "\u{26a0}\u{fe0f}".to_string(), true),
            (2, 2, "Y".to_string(), false),
            (3, 0, "\u{2764}\u{fe0f}\u{200d}\u{1f525}".to_string(), true),
            (3, 2, "W".to_string(), false),
            (4, 0, "p".to_string(), false),
            (5, 1, "q".to_string(), false),
        ]);
        cells
    }

    /// A late screen follower is painted with the cells tmux shows for the
    /// same bytes: the recorder's terminal model is the fork's parser, with no
    /// filter of its own. The follower's terminal is stood in for by a 20x6
    /// vt100 screen fed the snapshot it was sent (the snapshot positions
    /// every row and the cursor absolutely; fed to tmux it gives the same
    /// layout). Fails with the fork at 2a2fc6a: X wraps onto row 1, the VS16
    /// character and the heart are narrow cells, and `q` is printed on `p`'s
    /// row.
    #[tokio::test]
    async fn a_screen_follower_is_painted_as_tmux_lays_out_the_screen() {
        use tokio::io::AsyncWriteExt as _;
        let mut log = TestLog::new("a-screen-follower-is-painted-as-tmux-lays-out-the-screen");
        let backlog = Arc::new(Mutex::new(SessionBacklog::with_screen(16, 1 << 20, 20, 6)));
        let (tx, _) = broadcast::channel(16);
        publish_follower_frame(
            &backlog,
            &tx,
            &TaskManagerMessage::PtyData(FORK_CASES.as_bytes().to_vec()),
        );
        let (server, mut follower) = tokio::io::duplex(1 << 16);
        let served = tokio::spawn(serve_follower(server, follower_hub(backlog)));
        follower
            .write_all(&FollowerToServer::RequestScreenBacklog.to_length_prefixed_bytes())
            .await
            .expect("write the request");
        let frames = drain_frames(&mut follower, Duration::from_millis(300)).await;
        served.abort();
        let mut terminal = vt100::Parser::new(6, 20, 0);
        for frame in &frames {
            if let ServerToFollower::PtyData(bytes) = frame {
                log.record(format!(
                    "follower PtyData: {:?}",
                    String::from_utf8_lossy(bytes)
                ));
                terminal.process(bytes);
            }
        }
        let screen = terminal.screen();
        let mut cells = Vec::new();
        for row in 0..6 {
            for col in 0..20 {
                if let Some(cell) = screen.cell(row, col).filter(|cell| cell.has_contents()) {
                    cells.push((row, col, cell.contents().to_string(), cell.is_wide()));
                }
            }
        }
        assert_eq!(
            cells,
            tmux_layout_of_fork_cases(),
            "the follower's cells, as (row, column, contents, wide)"
        );
        assert_eq!(screen.cursor_position(), (5, 2), "the follower's cursor");
    }

    /// EOF on the follower's input keeps live output streaming. Cancelling and
    /// joining the whole owner then closes BOTH stream halves, not only input.
    #[tokio::test]
    async fn test_session_socket_retirement_preserves_half_closed_follower_output() {
        use tokio::io::AsyncReadExt as _;
        let mut log = TestLog::new("follower-half-close-ownership");
        let (tx, _) = broadcast::channel(16);
        let (inject_tx, _inject_rx) = mpsc::unbounded_channel();
        let (resize_tx, _resize_rx) = mpsc::unbounded_channel();
        let hub = Arc::new(SessionHub {
            tx: tx.clone(),
            backlog: Arc::new(Mutex::new(SessionBacklog::new(16, 4096))),
            inject_tx,
            resize_tx,
            send_timeout_ms: 1000,
        });
        let (server, mut follower) = tokio::io::duplex(4096);
        let eof_seen = Arc::new(Notify::new());
        let mut owner = tokio::task::JoinSet::new();
        owner.spawn(serve_follower(
            EofWitness {
                stream: server,
                eof: eof_seen.clone(),
            },
            hub,
        ));
        let floor = tokio::time::timeout(
            Duration::from_secs(5),
            ServerToFollower::read_from(&mut follower),
        )
        .await;
        follower.shutdown().await.unwrap();
        let half_close = tokio::time::timeout(Duration::from_secs(5), eof_seen.notified()).await;
        // Current-thread runtime: the EOF-observing poll has returned before
        // this task resumes, so this output cannot race ahead of input EOF.
        let payload = b"LIVE_AFTER_INPUT_EOF".to_vec();
        let published =
            tx.send(ServerToFollower::PtyData(payload.clone()).to_length_prefixed_bytes());
        let output = tokio::time::timeout(
            Duration::from_secs(5),
            ServerToFollower::read_from(&mut follower),
        )
        .await;
        owner.abort_all();
        let joined = owner.join_next().await;
        let mut remaining = Vec::new();
        let eof =
            tokio::time::timeout(Duration::from_secs(5), follower.read_to_end(&mut remaining))
                .await;
        log.record(format!(
            "floor={floor:?} half_close={half_close:?} published={published:?} output={output:?} joined={joined:?} eof={eof:?}"
        ));
        assert!(matches!(
            floor,
            Ok(Ok(ServerToFollower::BacklogFloor { .. }))
        ));
        assert!(half_close.is_ok());
        assert!(published.is_ok());
        assert_eq!(output.unwrap().unwrap(), ServerToFollower::PtyData(payload));
        // Production behavior first: output survives the half-close, and
        // retiring the owner closes BOTH stream halves. The `joined` check below
        // is harness-shape bookkeeping about the `JoinSet`, not a claim about the
        // recorder; asserting it first let any change that merely lets
        // `serve_follower` return normally trip it before the both-halves-EOF
        // claim was ever evaluated.
        eof.expect("all stream halves must retire").expect("actual EOF");
        assert!(remaining.is_empty());
        assert!(matches!(joined, Some(Err(error)) if error.is_cancelled()));
    }

    /// Retain cleanup before readiness parsing, awaits, or assertions. No PID
    /// lookup/signalling is permitted in fixture teardown.
    struct OwnedRecorderTestCleanup(Box<dyn portable_pty::ChildKiller + Send + Sync>);

    impl OwnedRecorderTestCleanup {
        fn new(recorder: &PassthroughRecorder) -> Self {
            match recorder.pty_source.as_ref() {
                Some(PtySource::Spawned(session)) => {
                    Self(session.test_child_killer().expect("actual owned killer"))
                }
                _ => panic!("fixture must be a real spawned command"),
            }
        }
    }

    impl Drop for OwnedRecorderTestCleanup {
        fn drop(&mut self) {
            if let Err(error) = self.0.kill() {
                // The repo bans `eprintln!`; this is the same diagnostic through
                // the locked stderr handle the local convention requires.
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "Owned recorder fixture cleanup failed: {error}"
                );
            }
        }
    }

    #[derive(Debug)]
    struct FailOnceKiller {
        actual: Box<dyn portable_pty::ChildKiller + Send + Sync>,
        attempts: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl portable_pty::ChildKiller for FailOnceKiller {
        fn kill(&mut self) -> std::io::Result<()> {
            if self.attempts.fetch_add(1, Ordering::SeqCst) == 0 {
                Err(std::io::Error::other(
                    "injected transient owned-kill failure",
                ))
            } else {
                self.actual.kill()
            }
        }

        fn clone_killer(&self) -> Box<dyn portable_pty::ChildKiller + Send + Sync> {
            Box::new(Self {
                actual: self.actual.clone_killer(),
                attempts: self.attempts.clone(),
            })
        }
    }

    /// One shutdown request must retry a transient kill failure using the same
    /// real command capability; a second client request cannot supply the retry.
    #[tokio::test]
    async fn test_owned_retirement_retries_kill_without_second_shutdown() {
        let mut log = TestLog::new("owned-kill-retry");
        let mut recorder = PassthroughRecorder::start(owned_test_config()).await.unwrap();
        let _cleanup = OwnedRecorderTestCleanup::new(&recorder);
        let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        if let Some(PtySource::Spawned(session)) = recorder.pty_source.as_mut() {
            session.test_wrap_child_killer(|actual| {
                Box::new(FailOnceKiller {
                    actual,
                    attempts: attempts.clone(),
                })
            });
        }
        recorder.shutdown();
        let result = tokio::time::timeout(Duration::from_secs(10), recorder.run()).await;
        let attempts = attempts.load(Ordering::SeqCst);
        log.record(format!("attempts={attempts} result={result:?}"));
        assert!(
            result
                .expect("retry must be autonomous")
                .expect("owned cleanup")
                .retirement
                .permits_command_release()
        );
        assert_eq!(
            attempts, 2,
            "one injected failure and one actual successful kill"
        );
    }

    /// An actual AHR ownership/finalization error remains visible after process
    /// cleanup, without erasing the already-established command-retirement proof.
    #[tokio::test]
    async fn test_owned_retirement_preserves_proof_after_writer_finalization_failure() {
        let mut log = TestLog::new("owned-finalization-error");
        let temp = tempfile::tempdir().unwrap();
        let mut recorder = PassthroughRecorder::start(PassthroughRecorderConfig {
            out_file: Some(temp.path().join("command.ahr")),
            ..owned_test_config()
        })
        .await
        .unwrap();
        let _cleanup = OwnedRecorderTestCleanup::new(&recorder);
        let writer = match recorder.pty_source.as_ref() {
            Some(PtySource::Spawned(session)) => {
                session.test_writer_reference().expect("actual AHR writer")
            }
            _ => panic!("fixture must use owned recording"),
        };
        recorder.shutdown();
        let result = tokio::time::timeout(Duration::from_secs(10), recorder.run()).await;
        drop(writer); // Release the test's deliberate extra writer owner before assertions.
        log.record(format!("result={result:?}"));
        let result = result.expect("finalization must terminate").expect("physical cleanup proof");
        assert!(result.retirement.permits_command_release());
        assert!(
            result
                .recording_error
                .as_deref()
                .is_some_and(|error| error.contains("Writer still has references"))
        );
    }

    fn create_test_log(test_name: &str) -> PathBuf {
        let dir = PathBuf::from("target/test-logs/ah-recorder");
        std::fs::create_dir_all(&dir).expect("create ah-recorder test log directory");
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system time should be after Unix epoch")
            .as_nanos();
        let path = dir.join(format!("{test_name}-{}-{now}.log", std::process::id()));
        let mut file = std::fs::File::create(&path).expect("create ah-recorder test log");
        writeln!(file, "test_name={test_name}").expect("write test log header");
        writeln!(file, "pid={}", std::process::id()).expect("write test log pid");
        path
    }

    struct TestLog {
        path: PathBuf,
        file: std::fs::File,
    }

    impl TestLog {
        fn new(name: &str) -> Self {
            let mut path = std::env::temp_dir();
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system clock before epoch")
                .as_nanos();
            path.push(format!(
                "ah-recorder-{name}-{}-{nanos}.log",
                std::process::id()
            ));
            let file = std::fs::File::create(&path).expect("create test log");
            Self { path, file }
        }

        fn record(&mut self, msg: impl AsRef<str>) {
            use std::io::Write;

            writeln!(self.file, "{}", msg.as_ref()).expect("write test log");
        }
    }

    impl Drop for TestLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                use std::io::Write;

                let _ = self.file.flush();
                let msg = if let Ok(meta) = std::fs::metadata(&self.path) {
                    format!(
                        "test log available at {} ({} bytes)",
                        self.path.display(),
                        meta.len()
                    )
                } else {
                    format!("test log available at {}", self.path.display())
                };
                let _ = writeln!(std::io::stderr(), "{msg}");
            }
        }
    }

    /// Verifies SessionBacklog stores frames and tracks byte counts correctly.
    #[tokio::test]
    async fn test_session_backlog() {
        let mut backlog = SessionBacklog::new(10, 1024);

        // Add some frames (raw byte count == framed len here for simplicity).
        for i in 0..5 {
            backlog.push(vec![i; 10], 10);
        }

        assert_eq!(backlog.frames.len(), 5);
        assert_eq!(backlog.total_bytes, 50);
        assert_eq!(backlog.total_raw_bytes(), 50);
        // Nothing evicted yet ⇒ the floor is still 0 (fully buffered).
        assert_eq!(backlog.earliest_raw_offset(), 0);

        // Snapshot should return all frames
        let snapshot = backlog.snapshot();
        assert_eq!(snapshot.len(), 5);
    }

    /// Verifies SessionBacklog evicts oldest frames when exceeding max_frames limit.
    #[tokio::test]
    async fn test_session_backlog_eviction() {
        let mut backlog = SessionBacklog::new(3, 100);

        // Add more frames than max_frames
        for i in 0..10 {
            backlog.push(vec![i; 5], 5);
        }

        // Should be capped at max_frames
        assert!(backlog.frames.len() <= 3);
    }

    /// Session-Sharing M14: the backlog advertises the recording-byte offset of
    /// the earliest surviving byte, advancing it as frames are evicted. Control
    /// frames (raw = 0) do not move the floor; the floor equals the sum of raw
    /// bytes evicted and matches `total_raw_bytes - surviving_raw`.
    #[tokio::test]
    async fn test_session_backlog_earliest_raw_offset_tracks_eviction() {
        // A tight byte budget forces eviction of the earliest data frames.
        let mut backlog = SessionBacklog::new(1024, 40);

        // Two PtyData frames of raw 10 and 15, then a control frame (raw 0),
        // then a large PtyData frame that forces the earlier ones out.
        backlog.push(vec![0u8; 10], 10); // absolute [0, 10)
        backlog.push(vec![1u8; 15], 15); // absolute [10, 25)
        backlog.push(vec![2u8; 6], 0); // control frame, no raw bytes
        assert_eq!(backlog.earliest_raw_offset(), 0, "no eviction yet");
        assert_eq!(backlog.total_raw_bytes(), 25);

        // Push a big frame so the ring exceeds 40 framed bytes and evicts the
        // two earliest data frames (raw 10 + 15 = 25) and the control frame.
        backlog.push(vec![3u8; 30], 30); // absolute [25, 55)

        // The earliest surviving byte is now at recording-byte offset 25 — the
        // sum of the evicted data frames' raw counts (the control frame added 0).
        assert_eq!(
            backlog.earliest_raw_offset(),
            25,
            "floor = sum of evicted raw PTY bytes"
        );
        assert_eq!(backlog.total_raw_bytes(), 55);
    }

    #[test]
    fn output_buffer_cap_keeps_newest_bytes() {
        let mut log = TestLog::new("output-buffer-cap-keeps-newest-bytes");
        let buffer = Arc::new(Mutex::new(Vec::new()));

        append_to_output_buffer(&buffer, b"abcdef", Some(8));
        append_to_output_buffer(&buffer, b"ghij", Some(8));
        append_to_output_buffer(&buffer, b"klmnop", Some(8));

        let captured = buffer.lock().expect("output buffer lock").clone();
        log.record(format!("captured={:?}", String::from_utf8_lossy(&captured)));
        assert_eq!(captured, b"ijklmnop");
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn no_socket_recorder_yields_while_child_is_quiet() {
        use std::sync::atomic::Ordering;

        let mut log = TestLog::new("no-socket-recorder-yields-while-child-is-quiet");
        let timer_fired = Arc::new(AtomicBool::new(false));
        let timer_flag = Arc::clone(&timer_fired);

        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(30)).await;
            timer_flag.store(true, Ordering::SeqCst);
        });

        let config = PassthroughRecorderConfig {
            command: "/bin/sh".to_string(),
            args: vec!["-c".to_string(), "sleep 0.2".to_string()],
            session_socket_path: None,
            session_socket_grace_period_ms: 0,
            ..Default::default()
        };
        let mut recorder =
            PassthroughRecorder::start(config).await.expect("start no-socket recorder");
        let result = tokio::time::timeout(Duration::from_secs(3), recorder.run())
            .await
            .expect("recorder run timed out")
            .expect("recorder run");

        log.record(format!("exit_status={:?}", result.exit_status.code));
        log.record(format!(
            "timer_fired={}",
            timer_fired.load(Ordering::SeqCst)
        ));
        assert_eq!(result.exit_status.code, Some(0));
        assert!(
            timer_fired.load(Ordering::SeqCst),
            "recorder monopolized the current-thread runtime while follower channels were closed"
        );
    }

    /// Normal completion must not return while a helper from the recorded PTY
    /// process group can still retain the session workspace as its cwd.
    #[cfg(unix)]
    #[tokio::test]
    async fn normal_completion_terminates_residual_pty_process_group() {
        use nix::sys::stat::Mode;
        use nix::unistd::mkfifo;

        let mut log = TestLog::new("normal-completion-terminates-residual-pty-process-group");
        let temp = tempfile::tempdir().expect("create residual PTY process fixture");
        let workspace = temp.path().join("workspace");
        std::fs::create_dir(&workspace).expect("create retained workspace fixture");
        let descendant_pid_file = temp.path().join("descendant.pid");
        let release_fifo = temp.path().join("release.fifo");
        mkfifo(&release_fifo, Mode::S_IRUSR | Mode::S_IWUSR)
            .expect("create PTY leader release FIFO");

        let config = PassthroughRecorderConfig {
            command: "/bin/sh".to_owned(),
            args: vec![
                "-c".to_owned(),
                "trap '' HUP; sleep 300 & printf '%s\\n' \"$!\" >\"$AH_TEST_DESCENDANT_PID_FILE\"; IFS= read -r _ <\"$AH_TEST_RELEASE_FIFO\"; exit 0"
                    .to_owned(),
            ],
            env_vars: vec![
                (
                    "AH_TEST_DESCENDANT_PID_FILE".to_owned(),
                    descendant_pid_file.to_string_lossy().into_owned(),
                ),
                (
                    "AH_TEST_RELEASE_FIFO".to_owned(),
                    release_fifo.to_string_lossy().into_owned(),
                ),
            ],
            cwd: Some(workspace.clone()),
            session_socket_path: None,
            session_socket_grace_period_ms: 0,
            ..Default::default()
        };
        let mut recorder =
            PassthroughRecorder::start(config).await.expect("start residual PTY recorder");

        let readiness_deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !descendant_pid_file.is_file() && std::time::Instant::now() < readiness_deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        let descendant_pid = std::fs::read_to_string(&descendant_pid_file)
            .expect("PTY child did not report its workspace-holding descendant")
            .trim()
            .parse::<i32>()
            .expect("parse residual PTY descendant PID");
        // SAFETY: signal zero probes the fixture PID without changing it.
        let alive_before_leader_exit = unsafe { libc::kill(descendant_pid, 0) == 0 };

        {
            let mut release = std::fs::OpenOptions::new()
                .write(true)
                .open(&release_fifo)
                .expect("open PTY leader release FIFO");
            writeln!(release, "release").expect("release PTY leader");
        }

        let run_result = tokio::time::timeout(Duration::from_secs(10), recorder.run()).await;
        // SAFETY: signal zero probes the dedicated fixture PID.
        let alive_after_recorder = unsafe { libc::kill(descendant_pid, 0) == 0 };
        if alive_after_recorder {
            // SAFETY: fail-safe cleanup is restricted to the PID reported by
            // this test's own PTY descendant.
            unsafe {
                libc::kill(descendant_pid, libc::SIGKILL);
            }
        }
        log.record(format!("workspace={}", workspace.display()));
        log.record(format!("descendant_pid={descendant_pid}"));
        log.record(format!(
            "alive_before_leader_exit={alive_before_leader_exit}"
        ));
        log.record(format!("run_result={run_result:?}"));
        log.record(format!("alive_after_recorder={alive_after_recorder}"));

        assert!(
            alive_before_leader_exit,
            "fixture descendant did not retain the workspace before leader exit; log={}",
            log.path.display()
        );
        let result = run_result
            .expect("recorder did not finish residual process-group teardown")
            .expect("recorder failed residual process-group teardown");
        assert_eq!(
            result.exit_status.code,
            Some(0),
            "log={}",
            log.path.display()
        );
        assert!(
            !alive_after_recorder,
            "recorder returned while a PTY descendant retained the workspace; log={}",
            log.path.display()
        );
    }

    /// A native watcher can need a final polling pass after the child exits.
    /// Recorder finalization must request that catch-up and wait for channel
    /// closure instead of treating a brief idle period as end-of-stream.
    #[tokio::test]
    async fn coordinated_session_feed_drains_before_ahr_finalization() {
        use crate::{AhrEvent, AhrReader};

        let mut log = TestLog::new("coordinated-session-feed-drains-before-finalization");
        let temp = tempfile::tempdir().expect("create recorder test directory");
        let ahr_path = temp.path().join("events.ahr");
        let sentinel = br#"{"kind":"late-native-event","value":"catch-up-sentinel"}"#.to_vec();
        let (command, args) = if cfg!(windows) {
            (
                "cmd.exe".to_owned(),
                vec!["/C".to_owned(), "exit 0".to_owned()],
            )
        } else {
            ("sh".to_owned(), vec!["-c".to_owned(), "exit 0".to_owned()])
        };
        let config = PassthroughRecorderConfig {
            command,
            args,
            out_file: Some(ahr_path.clone()),
            session_socket_path: None,
            session_socket_grace_period_ms: 0,
            ..Default::default()
        };

        let mut recorder =
            PassthroughRecorder::start(config).await.expect("start passthrough recorder");
        let source_stop = Arc::new(AtomicBool::new(false));
        let feed_tx =
            recorder.session_event_feed_sender_with_source_stop(Arc::clone(&source_stop), None);
        assert_eq!(
            feed_tx.max_capacity(),
            SESSION_EVENT_FEED_CAPACITY,
            "native event feed must remain bounded"
        );
        let producer_payload = sentinel.clone();
        let producer = tokio::spawn(async move {
            tokio::time::timeout(Duration::from_secs(3), async {
                while !source_stop.load(Ordering::SeqCst) {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("recorder did not request native watcher shutdown");

            // This exceeds the old 150 ms idle receive window and models a
            // polling watcher completing one last source scan.
            tokio::time::sleep(Duration::from_millis(350)).await;
            feed_tx
                .send(SessionEventFeed {
                    tool_use_id: None,
                    event_kind_tag: crate::format::EVENT_TAG_AGENT_MESSAGE,
                    payload: producer_payload,
                    expects_snapshot: false,
                })
                .await
                .expect("recorder finalized before late native event arrived");
        });

        let result = tokio::time::timeout(Duration::from_secs(8), recorder.run())
            .await
            .expect("recorder timed out")
            .expect("recorder run failed");
        producer.await.expect("native event producer panicked");
        log.record(format!("exit_status={:?}", result.exit_status.code));

        let mut reader = AhrReader::new(&ahr_path).expect("open finalized AHR");
        let events = reader.read_all_events().expect("read finalized AHR");
        let matching = events
            .iter()
            .filter(|event| {
                matches!(
                    event,
                    AhrEvent::AgentEvent { payload, .. } if payload == &sentinel
                )
            })
            .count();
        log.record(format!("sentinel_events={matching}"));
        assert_eq!(
            matching, 1,
            "the finalized AHR must contain exactly one late native event"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn external_pty_would_block_waits_before_retry() {
        let mut log = TestLog::new("external-pty-would-block-waits-before-retry");
        let mut retry = Box::pin(wait_before_external_pty_retry());
        let waker = std::task::Waker::noop();
        let mut context = std::task::Context::from_waker(waker);

        let first_poll = std::future::Future::poll(retry.as_mut(), &mut context);
        let second_poll = std::future::Future::poll(retry.as_mut(), &mut context);
        log.record(format!(
            "first_poll={first_poll:?} second_poll={second_poll:?}"
        ));
        assert!(
            first_poll.is_pending() && second_poll.is_pending(),
            "WouldBlock retry must remain pending across immediate polls; log={}",
            log.path.display()
        );
    }

    // Note: Full integration tests for PassthroughRecorder are in
    // crates/ah-cli/tests/passthrough_recorder_multi_follower.rs
    // These tests validate multi-follower support, backlog delivery,
    // and late-joiner scenarios in a real environment.

    /// A recorder running on another task must be stoppable even when the child
    /// is idle and the PTY event stream has no data to wake the select loop.
    #[tokio::test]
    async fn shutdown_handle_terminates_idle_spawned_command() {
        let log_path = create_test_log("shutdown-handle-terminates-idle-spawned-command");
        let config = PassthroughRecorderConfig {
            command: "sleep".to_string(),
            args: vec!["30".to_string()],
            session_socket_grace_period_ms: 0,
            ..Default::default()
        };

        let local = tokio::task::LocalSet::new();
        let elapsed = local
            .run_until(async move {
                let mut recorder = PassthroughRecorder::start(config)
                    .await
                    .expect("long-running child should start under recorder");
                let shutdown = recorder.shutdown_handle();
                let started = std::time::Instant::now();
                let recorder_task = tokio::task::spawn_local(async move { recorder.run().await });

                tokio::time::sleep(Duration::from_millis(200)).await;
                shutdown.shutdown();

                let result = tokio::time::timeout(Duration::from_secs(8), recorder_task)
                    .await
                    .unwrap_or_else(|_| {
                        panic!(
                            "recorder did not stop after shutdown request; diagnostic log: {}",
                            log_path.display()
                        )
                    })
                    .expect("recorder task should not panic")
                    .expect("recorder should finalize after shutdown");
                assert_eq!(
                    result.exit_status.code, None,
                    "shutdown should end the recording without waiting for natural process exit"
                );
                started.elapsed()
            })
            .await;

        assert!(
            elapsed < Duration::from_secs(8),
            "recorder shutdown should beat the child command's natural 30s exit; elapsed={elapsed:?}"
        );
    }

    /// Session-Sharing M16 (part A): an externally-injected terminal
    /// snapshot-moment (the in-VM `AgentHarborFsSnapshotTrigger` path) is written into
    /// the MAIN recording as a `RecSnapshot`, correlated with its AgentHarborFS
    /// snapshot id via the encoded label and anchored at the current PTY byte
    /// offset. This is the recorder-side wiring that makes the in-VM (M15
    /// delegated) moment index non-empty — proving the recorder emits the
    /// snapshot, not just that a hand-written AHR can be re-read.
    #[cfg(unix)]
    #[tokio::test]
    async fn passthrough_recorder_writes_correlated_snapshot_moment() {
        use crate::{AhrEvent, AhrReader};

        let tmp = tempfile::tempdir().expect("temp dir");
        let ahr = tmp.path().join("events.ahr");
        let fs_id = "agentharborfs-snap-abc-123";
        let human = "shim-file-write:/workspace/out.txt:12";
        let label = ah_rest_api_contract::encode_fs_snapshot_moment_label(fs_id, Some(human));

        // The recorder appends every PTY data event to this buffer in the same
        // step that feeds it to the AHR pipeline, so seeing the line here
        // proves the pipeline's byte anchor has moved past it.
        let output = Arc::new(std::sync::Mutex::new(Vec::new()));
        let config = PassthroughRecorderConfig {
            command: "sh".to_string(),
            args: vec![
                "-c".to_string(),
                "printf 'line one\\r\\n'; sleep 30".to_string(),
            ],
            out_file: Some(ahr.clone()),
            output_buffer: Some(Arc::clone(&output)),
            session_socket_grace_period_ms: 0,
            pty_cols: 80,
            pty_rows: 24,
            ..Default::default()
        };

        let local = tokio::task::LocalSet::new();
        let injected_label = label.clone();
        local
            .run_until(async move {
                let mut recorder =
                    PassthroughRecorder::start(config).await.expect("start recorder");
                let (tx, rx) = mpsc::unbounded_channel();
                recorder.set_snapshot_receiver(rx);
                let shutdown = recorder.shutdown_handle();
                let task = tokio::task::spawn_local(async move { recorder.run().await });

                // Wait until the `printf` output has flowed through the pipeline
                // so the moment anchors past byte 0. A fixed 400 ms sleep here
                // lost the race whenever the full suite was starting dozens of
                // other PTY children at the same moment: the moment was written
                // before the child's first byte, at offset 0. The command sleeps
                // 30 s after printing, so nothing else moves the anchor; the
                // bound only turns a hang into a failure.
                let started = std::time::Instant::now();
                loop {
                    if output
                        .lock()
                        .expect("output buffer lock")
                        .windows(b"line one".len())
                        .any(|window| window == b"line one")
                    {
                        break;
                    }
                    assert!(
                        started.elapsed() < Duration::from_secs(20),
                        "the child's output never reached the recorder"
                    );
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                tx.send(RecorderSnapshotMoment {
                    label: injected_label,
                    ts_ns: Some(123_456),
                })
                .expect("send snapshot moment");
                // Give the select loop time to write the RecSnapshot, then end
                // the recording via the shutdown handle (kills the sleeping child).
                tokio::time::sleep(Duration::from_millis(300)).await;
                shutdown.shutdown();

                tokio::time::timeout(Duration::from_secs(8), task)
                    .await
                    .expect("recorder finished before timeout")
                    .expect("recorder task did not panic")
                    .expect("recorder finalized");
            })
            .await;

        // Read the recording back and assert a correlated snapshot moment exists.
        let mut reader = AhrReader::new(&ahr).expect("open events.ahr");
        let events = reader.read_all_events().expect("read events");
        let snapshots: Vec<&crate::AhrSnapshot> = events
            .iter()
            .filter_map(|e| match e {
                AhrEvent::Snapshot(s) => Some(s),
                _ => None,
            })
            .collect();
        assert_eq!(
            snapshots.len(),
            1,
            "exactly one correlated terminal snapshot-moment was written to the MAIN recording"
        );
        let snap = snapshots[0];
        assert_eq!(
            snap.label.as_deref(),
            Some(label.as_str()),
            "the encoded AgentHarborFS-correlation label survives into the AHR"
        );
        let (decoded_fs, decoded_human) =
            ah_rest_api_contract::decode_fs_snapshot_moment_label(snap.label.as_deref().unwrap());
        assert_eq!(
            decoded_fs.as_deref(),
            Some(fs_id),
            "the AgentHarborFS snapshot id decodes back out of the moment label"
        );
        assert_eq!(decoded_human.as_deref(), Some(human));
        assert!(
            snap.pty_byte_offset.unwrap_or(0) >= b"line one\r\n".len() as u64,
            "the moment is anchored at/after the emitted PTY data: {:?}",
            snap.pty_byte_offset
        );
        assert_eq!(snap.ts_ns, 123_456, "the supplied timestamp is preserved");
    }

    /// Verifies RecordingStats tracks output bytes and line counts correctly.
    #[test]
    fn test_recording_stats_tracks_bytes_and_lines() {
        let mut stats = RecordingStats::new();
        assert_eq!(stats.total_output_bytes, 0);
        assert_eq!(stats.total_lines, 0);

        // Process data with newlines
        stats.process_data(b"Hello\n");
        assert_eq!(stats.total_output_bytes, 6);
        assert_eq!(stats.total_lines, 1);

        // Process more data
        stats.process_data(b"World\nLine 2\n");
        assert_eq!(stats.total_output_bytes, 6 + 13);
        assert_eq!(stats.total_lines, 3);

        // Process data without newlines
        stats.process_data(b"No newline here");
        assert_eq!(stats.total_output_bytes, 6 + 13 + 15);
        assert_eq!(stats.total_lines, 3); // No new lines
    }

    /// Verifies RecordingStats handles empty data correctly.
    #[test]
    fn test_recording_stats_empty_data() {
        let mut stats = RecordingStats::new();
        stats.process_data(b"");
        assert_eq!(stats.total_output_bytes, 0);
        assert_eq!(stats.total_lines, 0);
    }

    /// SC17: `default_mitm_proxy_env` covers the canonical provider
    /// base URLs and points every entry at the localhost proxy.
    #[test]
    fn default_mitm_proxy_env_covers_known_providers() {
        let addr: SocketAddr = "127.0.0.1:5555".parse().expect("parse addr");
        let env = default_mitm_proxy_env(addr);

        // OpenAI-style endpoints get the `/v1` suffix.
        assert_eq!(
            env.get("OPENAI_API_BASE").map(String::as_str),
            Some("http://127.0.0.1:5555/v1")
        );
        assert_eq!(
            env.get("OPENAI_BASE_URL").map(String::as_str),
            Some("http://127.0.0.1:5555/v1")
        );

        // Anthropic / Gemini / Mistral etc. get the bare base URL.
        assert_eq!(
            env.get("ANTHROPIC_API_URL").map(String::as_str),
            Some("http://127.0.0.1:5555")
        );
        assert_eq!(
            env.get("ANTHROPIC_BASE_URL").map(String::as_str),
            Some("http://127.0.0.1:5555")
        );
        assert_eq!(
            env.get("GEMINI_API_BASE").map(String::as_str),
            Some("http://127.0.0.1:5555")
        );
        assert_eq!(
            env.get("GOOGLE_GENAI_BASE_URL").map(String::as_str),
            Some("http://127.0.0.1:5555")
        );
        assert_eq!(
            env.get("MISTRAL_API_BASE").map(String::as_str),
            Some("http://127.0.0.1:5555")
        );
        assert_eq!(
            env.get("COHERE_API_BASE").map(String::as_str),
            Some("http://127.0.0.1:5555")
        );
        assert_eq!(
            env.get("GROQ_API_BASE").map(String::as_str),
            Some("http://127.0.0.1:5555")
        );
    }

    /// SC17: `compose_recorder_env` merges baseline + proxy env without
    /// duplicating keys; later entries overwrite earlier ones.
    #[test]
    fn compose_recorder_env_overlays_proxy_env_on_baseline() {
        let addr: SocketAddr = "127.0.0.1:6000".parse().expect("parse addr");
        let proxy_env = default_mitm_proxy_env(addr);
        let baseline = vec![
            ("PWD".to_string(), "/work".to_string()),
            (
                "OPENAI_API_BASE".to_string(),
                "https://api.openai.com/v1".to_string(),
            ),
        ];
        let config = PassthroughRecorderConfig {
            command: "agent".to_string(),
            env_vars: baseline,
            mitm_proxy_env: Some(proxy_env),
            ..Default::default()
        };
        let merged = compose_recorder_env(&config);

        // PWD survives.
        let pwd = merged.iter().find(|(k, _)| k == "PWD").expect("PWD preserved").1.clone();
        assert_eq!(pwd, "/work");

        // The proxy env overrides the upstream URL.
        let openai = merged
            .iter()
            .find(|(k, _)| k == "OPENAI_API_BASE")
            .expect("OPENAI_API_BASE present")
            .1
            .clone();
        assert_eq!(openai, "http://127.0.0.1:6000/v1");

        // No duplicate keys.
        let mut seen = std::collections::HashSet::new();
        for (key, _) in &merged {
            assert!(
                seen.insert(key.clone()),
                "compose_recorder_env produced duplicate key {key}"
            );
        }
    }

    #[test]
    fn compose_recorder_env_quiets_recorded_child_logging_by_default() {
        let mut log = TestLog::new("compose-recorder-env-quiets-recorded-child-logging");
        let config = PassthroughRecorderConfig {
            command: "agent".to_string(),
            env_vars: vec![("PWD".to_string(), "/work".to_string())],
            ..Default::default()
        };

        let merged = compose_recorder_env(&config);
        log.record(format!("merged env: {merged:?}"));

        assert_eq!(
            merged
                .iter()
                .find(|(key, _)| key == "RUST_LOG")
                .map(|(_, value)| value.as_str()),
            Some(RECORDED_CHILD_DEFAULT_RUST_LOG),
            "recorded agents must not inherit verbose daemon logging; log={}",
            log.path.display()
        );
        assert_eq!(
            merged
                .iter()
                .find(|(key, _)| key == "RUST_BACKTRACE")
                .map(|(_, value)| value.as_str()),
            Some(RECORDED_CHILD_DEFAULT_RUST_BACKTRACE),
            "recorded agents should not inherit ambient backtrace settings; log={}",
            log.path.display()
        );
        assert_eq!(
            merged
                .iter()
                .find(|(key, _)| key == "RUST_LIB_BACKTRACE")
                .map(|(_, value)| value.as_str()),
            Some(RECORDED_CHILD_DEFAULT_RUST_BACKTRACE),
            "recorded agents should not inherit ambient library backtrace settings; log={}",
            log.path.display()
        );
    }

    #[test]
    fn compose_recorder_env_preserves_explicit_recorded_child_logging() {
        let mut log = TestLog::new("compose-recorder-env-preserves-explicit-logging");
        let config = PassthroughRecorderConfig {
            command: "agent".to_string(),
            env_vars: vec![
                ("RUST_LOG".to_string(), "ah_cli=debug".to_string()),
                ("RUST_BACKTRACE".to_string(), "1".to_string()),
            ],
            ..Default::default()
        };

        let merged = compose_recorder_env(&config);
        log.record(format!("merged env: {merged:?}"));

        assert_eq!(
            merged
                .iter()
                .find(|(key, _)| key == "RUST_LOG")
                .map(|(_, value)| value.as_str()),
            Some("ah_cli=debug"),
            "explicit per-recording RUST_LOG should remain available for debugging; log={}",
            log.path.display()
        );
        assert_eq!(
            merged
                .iter()
                .find(|(key, _)| key == "RUST_BACKTRACE")
                .map(|(_, value)| value.as_str()),
            Some("1"),
            "explicit per-recording RUST_BACKTRACE should remain available; log={}",
            log.path.display()
        );
        assert_eq!(
            merged.iter().filter(|(key, _)| key == "RUST_LOG").count(),
            1,
            "logging defaults must not duplicate an explicit RUST_LOG; log={}",
            log.path.display()
        );
    }

    /// SC17: when a trace-shim path is provided, the recorder injects
    /// the platform-appropriate dynamic-loader var; on Linux/macOS it
    /// prepends to any existing value.
    #[test]
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn compose_recorder_env_prepends_trace_shim_to_existing_loader_var() {
        let shim = PathBuf::from("/usr/local/lib/ah-trace-shim.so");
        #[cfg(target_os = "linux")]
        let var_name = "LD_PRELOAD";
        #[cfg(target_os = "macos")]
        let var_name = "DYLD_INSERT_LIBRARIES";

        let config = PassthroughRecorderConfig {
            command: "agent".to_string(),
            env_vars: vec![(var_name.to_string(), "/lib/libagentharborfs.so".to_string())],
            trace_shim_path: Some(shim.clone()),
            ..Default::default()
        };
        let merged = compose_recorder_env(&config);
        let loader_value = merged
            .iter()
            .find(|(k, _)| k == var_name)
            .expect("loader env var present")
            .1
            .clone();
        assert_eq!(
            loader_value,
            format!("{}:{}", shim.display(), "/lib/libagentharborfs.so"),
            "shim should be prepended to existing loader value"
        );
    }

    /// SC17: when no existing loader var is set, the recorder simply
    /// sets the dynamic-loader var to the shim path.
    #[test]
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn compose_recorder_env_sets_trace_shim_when_loader_var_absent() {
        let shim = PathBuf::from("/usr/local/lib/ah-trace-shim.dylib");
        #[cfg(target_os = "linux")]
        let var_name = "LD_PRELOAD";
        #[cfg(target_os = "macos")]
        let var_name = "DYLD_INSERT_LIBRARIES";

        let config = PassthroughRecorderConfig {
            command: "agent".to_string(),
            trace_shim_path: Some(shim.clone()),
            ..Default::default()
        };
        let merged = compose_recorder_env(&config);
        let loader_value = merged
            .iter()
            .find(|(k, _)| k == var_name)
            .expect("loader env var present")
            .1
            .clone();
        assert_eq!(loader_value, shim.display().to_string());
    }

    #[cfg(unix)]
    use crate::pty_utils::{PtyMasterHandle, create_pty_pair, dup_fd};
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    #[cfg(unix)]
    use std::os::unix::io::{AsRawFd, FromRawFd, IntoRawFd};
    /// Regression: session sockets are capability-bearing endpoints for PTY
    /// output and injected input. After the configured grace period expires,
    /// the socket must stop accepting stale followers and disappear from the
    /// filesystem.
    #[cfg(unix)]
    #[tokio::test]
    async fn session_socket_expires_after_grace_period() {
        let mut log = TestLog::new("session_socket_expires_after_grace_period");
        let tmp_dir = tempfile::tempdir().expect("Failed to create temp dir");
        let socket_path = tmp_dir.path().join("session.sock");
        log.record(format!("socket path: {}", socket_path.display()));

        let config = PassthroughRecorderConfig {
            command: "sh".to_string(),
            args: vec!["-c".to_string(), "printf secret-output".to_string()],
            session_socket_path: Some(socket_path.clone()),
            session_socket_grace_period_ms: 20,
            pty_cols: 80,
            pty_rows: 24,
            ..Default::default()
        };
        let mut recorder =
            PassthroughRecorder::start(config).await.expect("Failed to start recorder");
        assert!(
            socket_path.exists(),
            "socket should exist while recorder is running"
        );

        let result = recorder.run().await.expect("recorder run");
        log.record(format!("exit status: {:?}", result.exit_status.code));
        assert!(
            result.exit_status.success(),
            "recorder command should succeed"
        );

        tokio::time::sleep(Duration::from_millis(50)).await;
        let still_exists = socket_path.exists();
        log.record(format!("socket exists after grace: {still_exists}"));
        assert!(
            !still_exists,
            "session socket must be removed after its grace period expires"
        );

        let connect_result =
            tokio::time::timeout(Duration::from_millis(200), ah_ipc::connect(&socket_path)).await;
        assert!(
            !matches!(connect_result, Ok(Ok(_))),
            "stale session socket accepted a follower after expiry"
        );
    }

    /// Regression: permissive process umasks must not leave the session socket
    /// world/group accessible. Possession of the socket path allows both PTY
    /// observation and input injection, so the socket itself is chmodded to
    /// owner-only immediately after bind.
    #[cfg(unix)]
    #[test]
    fn session_socket_is_owner_only_even_with_permissive_umask() {
        crate::permissive_umask_test::run_under_permissive_umask(
            "passthrough_recorder::tests::session_socket_is_owner_only_even_with_permissive_umask",
            session_socket_is_owner_only_under_the_current_umask,
        );
    }

    #[cfg(unix)]
    fn session_socket_is_owner_only_under_the_current_umask() {
        let mut log = TestLog::new("session_socket_is_owner_only_even_with_permissive_umask");
        let tmp_dir = tempfile::tempdir().expect("Failed to create temp dir");
        let socket_dir = tmp_dir.path().join("public-sessions");
        std::fs::create_dir(&socket_dir).expect("create socket dir");
        std::fs::set_permissions(&socket_dir, std::fs::Permissions::from_mode(0o777))
            .expect("make socket dir permissive");
        let socket_path = socket_dir.join("session.sock");
        log.record(format!("socket path: {}", socket_path.display()));

        let pair = create_pty_pair(80, 24).expect("Failed to create PTY pair");
        let master = PtyMasterHandle::from_owned_fd(pair.master).expect("Failed to create handle");

        let config = PassthroughRecorderConfig {
            session_socket_path: Some(socket_path.clone()),
            pty_cols: 80,
            pty_rows: 24,
            ..Default::default()
        };
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("build tokio runtime");
        let recorder = runtime
            .block_on(PassthroughRecorder::from_pty_master(master, config))
            .expect("Failed to create recorder");
        assert!(recorder.session_socket.is_some());

        let mode = std::fs::symlink_metadata(&socket_path)
            .expect("socket metadata")
            .permissions()
            .mode()
            & 0o777;
        log.record(format!("socket mode: {mode:o}"));
        assert_eq!(mode, 0o600, "session socket must be owner-only");

        drop(recorder);
        assert!(
            !socket_path.exists(),
            "dropping recorder should revoke the socket capability"
        );
    }

    /// Test that from_pty_master creates a recorder with session socket
    #[cfg(unix)]
    #[tokio::test]
    async fn test_from_pty_master_creates_session_socket() {
        let tmp_dir = tempfile::tempdir().expect("Failed to create temp dir");
        let socket_path = tmp_dir.path().join("session.sock");

        // Create PTY pair
        let pair = create_pty_pair(80, 24).expect("Failed to create PTY pair");
        let master = PtyMasterHandle::from_owned_fd(pair.master).expect("Failed to create handle");

        // Create recorder from external PTY
        let config = PassthroughRecorderConfig {
            session_socket_path: Some(socket_path.clone()),
            pty_cols: 80,
            pty_rows: 24,
            ..Default::default()
        };

        let recorder = PassthroughRecorder::from_pty_master(master, config)
            .await
            .expect("Failed to create recorder");

        // Verify session socket was created
        assert!(recorder.session_socket.is_some());
        assert!(socket_path.exists());
    }

    /// Test external PTY relay: data written to slave appears at session socket
    ///
    /// This test uses tokio::task::spawn_local since PassthroughRecorder contains
    /// Rc<RefCell<>> which is not Send. We use LocalSet to run it.
    #[cfg(unix)]
    #[tokio::test]
    async fn test_external_pty_relay_data() {
        use tokio::net::UnixStream;
        use tokio::time::timeout;

        let tmp_dir = tempfile::tempdir().expect("Failed to create temp dir");
        let socket_path = tmp_dir.path().join("session.sock");

        // Create PTY pair
        let pair = create_pty_pair(80, 24).expect("Failed to create PTY pair");
        let slave_dup = dup_fd(&pair.slave).expect("Failed to dup slave");
        drop(pair.slave);

        let master = PtyMasterHandle::from_owned_fd(pair.master).expect("Failed to create handle");

        let config = PassthroughRecorderConfig {
            session_socket_path: Some(socket_path.clone()),
            session_socket_grace_period_ms: 0,
            pty_cols: 80,
            pty_rows: 24,
            ..Default::default()
        };

        let mut recorder = PassthroughRecorder::from_pty_master(master, config)
            .await
            .expect("Failed to create recorder");

        // Use LocalSet since PassthroughRecorder is not Send
        let local = tokio::task::LocalSet::new();

        // Clone socket_path for use in the local task
        let socket_path_clone = socket_path.clone();

        local
            .run_until(async move {
                // Spawn the recorder event loop in LocalSet
                let recorder_handle = tokio::task::spawn_local(async move { recorder.run().await });

                // Give the recorder time to start
                tokio::time::sleep(Duration::from_millis(50)).await;

                // Connect a follower to the session socket
                let mut follower = timeout(
                    Duration::from_secs(2),
                    UnixStream::connect(&socket_path_clone),
                )
                .await
                .expect("Follower connect timeout")
                .expect("Follower connect failed");

                // Write data to the slave side (simulating remote process output)
                let write_thread = std::thread::spawn(move || {
                    use std::io::Write;
                    let mut slave_file =
                        unsafe { std::fs::File::from_raw_fd(slave_dup.into_raw_fd()) };
                    std::thread::sleep(std::time::Duration::from_millis(50));
                    slave_file.write_all(b"hello from external pty\n").expect("Write failed");
                    slave_file.flush().expect("Flush failed");
                    // Close to signal EOF
                    drop(slave_file);
                });

                // Read from follower and verify we get the data
                let mut buf = vec![0u8; 256];
                let mut total_read = 0;
                let deadline = tokio::time::Instant::now() + Duration::from_secs(3);

                while tokio::time::Instant::now() < deadline {
                    use tokio::io::AsyncReadExt;
                    match timeout(
                        Duration::from_millis(500),
                        follower.read(&mut buf[total_read..]),
                    )
                    .await
                    {
                        Ok(Ok(0)) => break, // EOF
                        Ok(Ok(n)) => {
                            total_read += n;
                            let data = String::from_utf8_lossy(&buf[..total_read]);
                            if data.contains("hello") {
                                break;
                            }
                        }
                        Ok(Err(e)) => {
                            panic!("Read error in test: {}", e);
                        }
                        Err(_) => {
                            // Timeout, try again
                        }
                    }
                }

                write_thread.join().expect("Write thread panicked");

                // The recorder should have exited on EOF from the slave
                let _ = timeout(Duration::from_secs(2), recorder_handle).await;

                // We received TaskManagerMessage-framed data, so check for the pattern
                // in the raw bytes (the framing includes length prefix + message type)
                assert!(
                    total_read > 0,
                    "Should have received some data from follower"
                );
            })
            .await;
    }

    /// A sandboxed process that reaches a headless recorder's session socket
    /// gets nothing through it: the recorder closes the connection when it
    /// accepts it, before the backlog. A follower from this unsandboxed
    /// process gets the backlog (the control). The sandboxed process must have
    /// connected, and its connection must end while the recorder still serves.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    async fn a_sandboxed_process_gets_no_output_from_a_headless_session_socket() {
        use tokio::io::AsyncReadExt as _;
        let tmp_dir = tempfile::tempdir().expect("Failed to create temp dir");
        let socket_path = tmp_dir.path().join("session.sock");
        let (inject_tx, _inject_rx) = mpsc::unbounded_channel::<Vec<u8>>();
        let (resize_tx, _resize_rx) = mpsc::unbounded_channel::<(u16, u16)>();
        let config = PassthroughRecorderConfig::default();
        let mut session_socket = SessionSocket::start(
            &socket_path,
            inject_tx,
            resize_tx,
            config.session_socket_max_frames,
            config.session_socket_max_bytes,
            config.follower_send_timeout_ms,
            (80, 24),
        )
        .await
        .expect("Failed to start session socket");
        session_socket.broadcast_data(b"the session's output".to_vec());
        let frame = TaskManagerMessage::PtyData(b"the session's output".to_vec())
            .to_length_prefixed_bytes();

        let mut sandboxed = ah_ipc::peer::sandboxed_peer::spawn(&socket_path, b"")
            .expect("start the sandboxed process");
        // The control: a follower from this process gets the backlog.
        let mut host = tokio::net::UnixStream::connect(&socket_path).await.expect("connect");
        let mut seen = Vec::new();
        let mut chunk = [0u8; 4096];
        while !seen.windows(frame.len()).any(|window| window == frame.as_slice()) {
            let read = tokio::time::timeout(Duration::from_secs(10), host.read(&mut chunk))
                .await
                .expect("the host follower gets the backlog within 10s")
                .expect("read the backlog");
            assert!(read > 0, "the recorder closed the host follower");
            seen.extend_from_slice(&chunk[..read]);
        }
        // A refused connection is closed at accept, so the sandboxed process
        // ends by itself while the recorder still serves; an admitted one
        // would be kept until the recorder ends.
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let read = sandboxed.read_until_closed();
            let _ = done_tx.send((read, sandboxed.wait()));
        });
        let ended_by_itself = tokio::task::spawn_blocking(move || {
            done_rx.recv_timeout(std::time::Duration::from_secs(20))
        })
        .await
        .expect("join the wait");
        drop(host);
        session_socket.shutdown().await;
        let (read, ended) =
            ended_by_itself.expect("the recorder closes a sandboxed connection while it serves");
        assert_eq!(
            ended.expect("wait for the sandboxed process"),
            0,
            "the sandboxed process must have connected"
        );
        let read = read.expect("read what the sandboxed process got");
        assert!(
            read.is_empty(),
            "a sandboxed process got {} bytes from the session socket",
            read.len()
        );
    }

    /// Test that the external PTY mode properly handles the inject channel.
    ///
    /// This is a simpler test that verifies the inject_rx channel is wired up
    /// correctly by directly sending to the channel rather than going through
    /// the session socket protocol.
    ///
    #[cfg(unix)]
    #[tokio::test]
    async fn test_external_pty_inject_channel() {
        let mut log = TestLog::new("external_pty_inject_channel");
        let tmp_dir = tempfile::tempdir().expect("Failed to create temp dir");
        let socket_path = tmp_dir.path().join("session.sock");
        log.record(format!("socket_path={}", socket_path.display()));

        // Create PTY pair
        let pair = create_pty_pair(80, 24).expect("Failed to create PTY pair");
        let slave_dup = dup_fd(&pair.slave).expect("Failed to dup slave");
        drop(pair.slave);

        let master = PtyMasterHandle::from_owned_fd(pair.master).expect("Failed to create handle");

        // Create channels manually so we can inject directly
        let (inject_tx, inject_rx) = mpsc::unbounded_channel::<Vec<u8>>();
        let (resize_tx, resize_rx) = mpsc::unbounded_channel::<(u16, u16)>();

        // Create the recorder without starting the full session socket
        let config = PassthroughRecorderConfig {
            session_socket_path: Some(socket_path.clone()),
            session_socket_grace_period_ms: 0,
            pty_cols: 80,
            pty_rows: 24,
            ..Default::default()
        };

        // We'll build the recorder directly with our channels
        let session_socket = SessionSocket::start(
            &socket_path,
            inject_tx.clone(),
            resize_tx.clone(),
            config.session_socket_max_frames,
            config.session_socket_max_bytes,
            config.follower_send_timeout_ms,
            (config.pty_cols, config.pty_rows),
        )
        .await
        .expect("Failed to start session socket");

        let (reader, writer) = master.split();
        let writer = Arc::new(tokio::sync::Mutex::new(writer));
        let running = Arc::new(AtomicBool::new(true));

        let mut recorder = PassthroughRecorder {
            config,
            session_socket: Some(session_socket),
            pty_source: Some(PtySource::External { reader, writer }),
            inject_rx,
            inject_tx: inject_tx.clone(),
            resize_rx,
            snapshot_rx: None,
            session_event_rx: None,
            session_event_source_stop: None,
            session_event_source_stop_notice: None,
            running,
            shutdown_notify: Arc::new(Notify::new()),
            child_pid: None,
        };
        let shutdown = recorder.shutdown_handle();

        // Use LocalSet since PassthroughRecorder is not Send
        let local = tokio::task::LocalSet::new();

        local
            .run_until(async move {
                // Spawn the recorder event loop in LocalSet
                let recorder_handle = tokio::task::spawn_local(async move { recorder.run().await });

                // Send directly to the inject channel (bypassing session socket protocol)
                inject_tx.send(b"direct inject\n".to_vec()).expect("Failed to send inject");
                log.record("queued direct injection");

                // Reading is blocking work. Awaiting spawn_blocking keeps this
                // LocalSet free to run the recorder that consumes inject_rx.
                let result = tokio::task::spawn_blocking(move || {
                    use std::io::Read;
                    let mut slave_file =
                        unsafe { std::fs::File::from_raw_fd(slave_dup.into_raw_fd()) };
                    let mut buf = [0u8; 64];
                    let mut poll_fd = libc::pollfd {
                        fd: slave_file.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    };
                    let ready = unsafe { libc::poll(&mut poll_fd, 1, 2_000) };
                    if ready <= 0 {
                        return Err(format!(
                            "PTY did not become readable: poll={ready}, errno={}",
                            std::io::Error::last_os_error()
                        ));
                    }
                    if poll_fd.revents & libc::POLLIN == 0 {
                        return Err(format!(
                            "PTY became ready without input: revents={:#x}",
                            poll_fd.revents
                        ));
                    }
                    match slave_file.read(&mut buf) {
                        Ok(n) if n > 0 => Ok(String::from_utf8_lossy(&buf[..n]).to_string()),
                        Ok(n) => Err(format!("PTY returned an empty read: {n}")),
                        Err(error) => Err(format!("PTY read failed: {error}")),
                    }
                })
                .await
                .expect("PTY read worker panicked");
                log.record(format!("read_result={result:?}"));

                shutdown.shutdown();
                let recorder_result = tokio::time::timeout(Duration::from_secs(1), recorder_handle)
                    .await
                    .expect("recorder did not stop after shutdown")
                    .expect("recorder task panicked")
                    .expect("recorder run failed");
                log.record(format!(
                    "recorder_exit={:?}",
                    recorder_result.exit_status.code
                ));

                assert!(
                    result.as_ref().map(|s| s.contains("direct")).unwrap_or(false),
                    "Expected 'direct' in slave output, got: {:?}",
                    result
                );
            })
            .await;
    }
}
