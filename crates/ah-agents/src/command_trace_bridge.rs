// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Command Trace Bridge - Connects CommandTraceServer to SessionEvent emission.
//!
//! This module provides the wiring between the command trace infrastructure (shim)
//! and the TUI's SessionEvent channel. When commands are executed under the shim
//! (via LD_PRELOAD on Linux, DYLD_INSERT_LIBRARIES on macOS, or DLL injection on
//! Windows), the shim sends
//! trace events to a CommandTraceServer. This bridge converts those events to
//! SessionEvents and broadcasts them through the TaskManager channel.
//!
//! # Architecture
//!
//! ```text
//!                                         +-----------------+
//!                                         |   TUI/Consumer  |
//!                                         |  (SessionEvent) |
//!                                         +--------^--------+
//!                                                  |
//!                                         broadcast::Receiver
//!                                                  |
//! +----------+      +-------------------+    +-----+------+
//! |  Shim    | ---> | CommandTraceServer| -> |   Bridge   |
//! | (process)|      | (platform IPC)    |    | (converts) |
//! +----------+      +-------------------+    +------------+
//! ```
//!
//! # Usage
//!
//! The bridge is typically used alongside terminal command execution:
//!
//! ```no_run
//! use ah_agents::command_trace_bridge::{CommandTraceBridge, CommandTraceBridgeConfig};
//! use ah_core::task_manager::SessionEvent;
//! use std::path::PathBuf;
//! use tokio::sync::broadcast;
//!
//! #[tokio::main]
//! async fn main() -> anyhow::Result<()> {
//!     // Create a broadcast channel for SessionEvents
//!     let (event_tx, mut event_rx) = broadcast::channel(100);
//!
//!     // Create and start the bridge
//!     let config = CommandTraceBridgeConfig::new(PathBuf::from("/tmp/trace.sock"));
//!     let bridge = CommandTraceBridge::start(config, event_tx).await?;
//!
//!     // The socket path can be passed to commands via environment variables:
//!     // AH_CMDTRACE_SOCKET=/tmp/trace.sock
//!
//!     // When commands run under the shim, events will be received:
//!     while let Ok(event) = event_rx.recv().await {
//!         println!("Received event: {:?}", event);
//!     }
//!
//!     // Shutdown the bridge when done
//!     bridge.shutdown().await;
//!
//!     Ok(())
//! }
//! ```
//!
//! # Anti-halting
//!
//! A bridge started with [`CommandTraceBridgeConfig::anti_halting`] also runs
//! the Anti-Halting Monitor over the commands it sees
//! ([`live_anti_halting`]): one monitor per command, conclusions published to
//! the session's notification queue, and recoveries recorded as
//! `AntiHaltingResumeConfirmed` session events.

pub mod command_placement;
pub mod live_anti_halting;
/// The production `auto_background` takeover transport (`ah-command-relay`).
#[cfg(unix)]
pub mod relay_takeover;

use ah_command_trace_proto::{CommandChunk, CommandEnd, CommandStart, FileWrite, Request};
use ah_command_trace_server::CommandTraceServer;
use ah_command_trace_server::exec_policy::RemovalPolicy;
use ah_core::task_manager::SessionEvent;
use chrono::{DateTime, TimeZone, Utc};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::{broadcast, oneshot};
use tracing::{debug, error, info};

pub use command_placement::{AgentCommandEvent, AgentCommands};
pub use live_anti_halting::{
    AgentActivity, AgentActivityReader, AgentBackgroundLaunches, AgentFileWrites, BackgroundLaunch,
    CommandTakeover, EnvScriptLaunch, LiveAntiHalting, LiveAntiHaltingInput, LiveAntiHaltingSetup,
    OpenStallIncident, OpenStallIncidents, ReportedAgent, agent_shim_incompatibility,
    env_script_launch, recorded_image_blocker, recorded_image_blocker_in, sip_replacement_env,
    sip_replacement_launch,
};
#[cfg(unix)]
pub use relay_takeover::{RelayTakeover, find_relay_binary};

/// Configuration for the command trace bridge.
#[derive(Debug, Clone)]
pub struct CommandTraceBridgeConfig {
    /// Path to the IPC endpoint where the CommandTraceServer will listen.
    /// This path should be passed to commands via the AH_CMDTRACE_SOCKET
    /// environment variable when launching them under the shim.
    pub socket_path: PathBuf,
    /// Run the Anti-Halting Monitor over the traced commands, for the session
    /// this describes. `None` traces without monitoring — the bridge of a
    /// process whose commands another bridge monitors, or a session whose
    /// configuration disables the monitor.
    pub anti_halting: Option<LiveAntiHaltingSetup>,
    /// Another bridge's endpoint every trace notification this bridge receives
    /// is also relayed to ([`Self::with_upstream`]).
    pub upstream: Option<PathBuf>,
    /// The session's removal policy, making this bridge the authority the
    /// shim asks before it execs a destructive-class command
    /// ([`Self::with_exec_policy`]). `None` leaves the exec-time veto
    /// unserved, and an `ExecCheck` that reaches an unserved bridge is
    /// **denied**, because a shim that asked has such a command in hand.
    /// @spec specs/Agent-Safety-Prompts.md § "Exec-time veto"
    pub exec_policy: Option<RemovalPolicy>,
    /// Record the commits and pull/merge requests the traced commands create
    /// as badge attribution events ([`Self::with_badge_attribution`]). When
    /// unset, a bridge whose Anti-Halting Monitor records session events
    /// attributes through the same sink.
    pub badge_attribution: Option<BadgeAttributionSetup>,
    /// Report the agent's commands ([`Self::with_agent_commands`]).
    pub agent_commands: Option<AgentCommandsSetup>,
}

/// Where a bridge reports the agent's commands, and whose agent they are
/// ([`CommandTraceBridgeConfig::with_agent_commands`]).
#[derive(Debug, Clone)]
pub struct AgentCommandsSetup {
    /// The process hosting the recording (the recorder): the recorded command
    /// is its child, or its command supervisor's.
    pub agent_host_pid: u32,
    /// The session, for log lines.
    pub session_id: String,
    /// Where the agent's commands are reported.
    pub events: broadcast::Sender<AgentCommandEvent>,
}

/// Where a bridge records badge attribution events
/// (`specs/Public-Telemetry-Badges.md` § "Command Trace & Ref Observation").
#[derive(Debug, Clone)]
pub struct BadgeAttributionSetup {
    /// The Agent Harbor session the traced commands belong to.
    pub session_id: String,
    /// The session's workspace: the project its commits are attributed to.
    pub workspace_root: Option<PathBuf>,
    /// Where the attribution events go; the owner records them with the
    /// session (its `events.ahr`, and the daemon that uploads it).
    pub events: tokio::sync::mpsc::UnboundedSender<ah_rest_api_contract::SessionEvent>,
}

impl CommandTraceBridgeConfig {
    /// A bridge listening at `socket_path`, without a monitor.
    #[must_use]
    pub fn new(socket_path: impl Into<PathBuf>) -> Self {
        Self {
            socket_path: socket_path.into(),
            anti_halting: None,
            upstream: None,
            exec_policy: None,
            badge_attribution: None,
            agent_commands: None,
        }
    }

    /// Report the agent's commands on `setup.events`: the traced processes
    /// the Anti-Halting Monitor would take for commands, placed by the same
    /// rule ([`AgentCommands`]) whether or not this bridge runs the monitor.
    /// The recorder's command-trace snapshot trigger and its
    /// `ah.command_exec` spans are built from them
    /// (`specs/AHR-Event-Fusion.md` § "How the shim identifies top-level
    /// executions").
    #[must_use]
    pub fn with_agent_commands(mut self, setup: AgentCommandsSetup) -> Self {
        self.agent_commands = Some(setup);
        self
    }

    /// Attribute the commits and pull/merge requests the traced commands
    /// create, recording the events through `setup`.
    #[must_use]
    pub fn with_badge_attribution(mut self, setup: BadgeAttributionSetup) -> Self {
        self.badge_attribution = Some(setup);
        self
    }

    /// Also relay every trace notification (`CommandStart`, `CommandChunk`,
    /// `CommandEnd`, `FileWrite`) to the bridge listening at `upstream`.
    ///
    /// A recorder that injects the shim with its own socket replaces the
    /// `AH_CMDTRACE_SOCKET` its launcher may have set for the session (the
    /// REST executor's own bridge, with `enable_command_tracing`); relaying
    /// keeps that bridge fed instead of shadowing it. The relay never blocks
    /// the shim: notifications it cannot keep up with are dropped (logged
    /// once), an unreachable upstream is retried at the next one, and a
    /// connection that takes longer than [`UPSTREAM_IO_DEADLINE`] to connect
    /// or to take a notification is dropped and replaced at the next one.
    #[must_use]
    pub fn with_upstream(mut self, upstream: impl Into<PathBuf>) -> Self {
        self.upstream = Some(upstream.into());
        self
    }

    /// Monitor the traced commands per `setup`.
    #[must_use]
    pub fn with_anti_halting(mut self, setup: LiveAntiHaltingSetup) -> Self {
        self.anti_halting = Some(setup);
        self
    }

    /// Serve this session's exec-time veto from `policy`.
    ///
    /// The bridge already receives every `CommandStart` the shim reports;
    /// this makes it answer the shim's synchronous `ExecCheck` as well, which
    /// is the only point at which a destructive command can still be stopped
    /// with the expanded `argv` in view. The policy belongs to the session,
    /// so it is the launcher that states it — see
    /// `ah_command_trace_server::exec_policy::RemovalPolicy::for_session`,
    /// whose documentation explains why the server cannot derive it.
    #[must_use]
    pub fn with_exec_policy(mut self, policy: RemovalPolicy) -> Self {
        self.exec_policy = Some(policy);
        self
    }
}

/// Handle to a running command trace bridge.
///
/// The bridge runs a CommandTraceServer in the background and converts
/// incoming trace events to SessionEvents, broadcasting them through
/// the provided channel.
///
/// When the handle is dropped or `shutdown()` is called, the server
/// is gracefully stopped.
pub struct CommandTraceBridge {
    /// Shutdown signal sender
    shutdown_tx: Option<oneshot::Sender<()>>,

    /// Background task handle
    task_handle: Option<tokio::task::JoinHandle<()>>,

    /// Socket path for reference
    socket_path: PathBuf,

    /// The live Anti-Halting Monitor, when the bridge runs one.
    anti_halting: Option<LiveAntiHalting>,

    /// The task placing the agent's commands, when the bridge reports them.
    agent_commands: Option<AgentCommandsFeed>,

    /// Badge attribution jobs still reading Git, awaited at shutdown so a
    /// command that ended just before the session did is still recorded.
    badge_jobs: BadgeJobs,
}

/// The task placing the agent's commands ([`report_agent_commands`]), and its
/// input. The bridge keeps its own sender, to stop the task: the handler's
/// clones live as long as a traced process stays connected, which may outlast
/// the session (a daemon the agent left running).
struct AgentCommandsFeed {
    input: tokio::sync::mpsc::UnboundedSender<AgentCommandsInput>,
    task: tokio::task::JoinHandle<()>,
}

/// What [`report_agent_commands`] receives.
enum AgentCommandsInput {
    /// A `CommandStart` or `CommandEnd`, in the order the bridge received it.
    Request(Request),
    /// The bridge stops: the requests queued before this are still placed.
    Stop,
}

/// The running badge attribution jobs of one bridge.
type BadgeJobs = Arc<std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>>;

/// How long shutdown waits for badge attribution jobs still reading Git.
const BADGE_JOBS_SHUTDOWN_GRACE: tokio::time::Duration = tokio::time::Duration::from_secs(10);

impl CommandTraceBridge {
    /// Start the command trace bridge.
    ///
    /// This creates a platform IPC endpoint at the configured path and starts listening
    /// for trace events from the shim. Events are converted to SessionEvents
    /// and broadcast through the provided sender.
    ///
    /// # Arguments
    ///
    /// * `config` - Bridge configuration including socket path
    /// * `event_tx` - Broadcast sender for SessionEvents
    ///
    /// # Returns
    ///
    /// A handle to the running bridge. The bridge will continue running until
    /// `shutdown()` is called or the handle is dropped.
    ///
    /// # Errors
    ///
    /// Returns an error if the IPC endpoint cannot be created (e.g., permission denied,
    /// path too long, or directory doesn't exist).
    pub async fn start(
        config: CommandTraceBridgeConfig,
        event_tx: broadcast::Sender<SessionEvent>,
    ) -> anyhow::Result<Self> {
        // Ensure parent directory exists
        if let Some(parent) = config.socket_path.parent() {
            if !parent.exists() {
                std::fs::create_dir_all(parent)?;
            }
        }

        // Create shutdown channel
        let (shutdown_tx, shutdown_rx) = oneshot::channel();

        let socket_path = config.socket_path.clone();
        let socket_path_for_task = socket_path.clone();

        // Badge attribution records through the configured sink, else
        // through the monitor's: both are the session's recorded events. The
        // recorder runs in the session's workspace, which is the project.
        let badge_attribution = config.badge_attribution.or_else(|| {
            let (session_id, events) = config.anti_halting.as_ref()?.session_event_sink()?;
            Some(BadgeAttributionSetup {
                session_id,
                workspace_root: std::env::current_dir().ok(),
                events,
            })
        });
        let badge_jobs = BadgeJobs::default();
        let badge = badge_attribution.map(|setup| BadgeAttribution {
            observer: Arc::new(ah_command_trace_server::BadgeAttributionObserver::new(
                setup.session_id,
                setup.workspace_root,
            )),
            events: setup.events,
            jobs: Arc::clone(&badge_jobs),
        });
        let anti_halting = config.anti_halting.and_then(LiveAntiHalting::start);
        let monitor_input = anti_halting.as_ref().map(LiveAntiHalting::input);
        let agent_commands = config.agent_commands.map(|setup| {
            let (input, requests) = tokio::sync::mpsc::unbounded_channel();
            AgentCommandsFeed {
                input,
                task: tokio::spawn(report_agent_commands(setup, requests)),
            }
        });
        let agent_commands_input = agent_commands.as_ref().map(|feed| feed.input.clone());
        let relay = config
            .upstream
            .filter(|upstream| *upstream != socket_path)
            .map(UpstreamRelay::start);
        let exec_policy = config.exec_policy;

        // Spawn the server task
        let task_handle = tokio::spawn(async move {
            if let Err(e) = Self::run_server(
                socket_path_for_task.clone(),
                event_tx,
                monitor_input,
                agent_commands_input,
                relay,
                exec_policy,
                badge,
                shutdown_rx,
            )
            .await
            {
                error!(
                    socket_path = %socket_path_for_task.display(),
                    error = %e,
                    "Command trace bridge server error"
                );
            }
        });

        // Give the server a moment to bind
        tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;

        info!(
            socket_path = %socket_path.display(),
            "Command trace bridge started"
        );

        Ok(Self {
            shutdown_tx: Some(shutdown_tx),
            task_handle: Some(task_handle),
            socket_path,
            anti_halting,
            agent_commands,
            badge_jobs,
        })
    }

    /// The live Anti-Halting Monitor this bridge runs, if any — for sources of
    /// command observations other than the shim
    /// ([`LiveAntiHalting::record_file_write`]).
    #[must_use]
    pub fn anti_halting(&self) -> Option<&LiveAntiHalting> {
        self.anti_halting.as_ref()
    }

    /// Get the socket path for this bridge.
    ///
    /// This path should be passed to commands via the AH_CMDTRACE_SOCKET
    /// environment variable.
    pub fn socket_path(&self) -> &PathBuf {
        &self.socket_path
    }

    /// Gracefully shutdown the bridge.
    ///
    /// This stops the server and cleans up the socket file.
    pub async fn shutdown(mut self) {
        // Send shutdown signal
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }

        // Wait for the task to complete
        if let Some(handle) = self.task_handle.take() {
            let _ = tokio::time::timeout(tokio::time::Duration::from_secs(5), handle).await;
        }

        // The server is gone: the commands that ended just before the session
        // did are reported before this returns.
        if let Some(feed) = self.agent_commands.take() {
            let _ = feed.input.send(AgentCommandsInput::Stop);
            let _ = tokio::time::timeout(tokio::time::Duration::from_secs(5), feed.task).await;
        }

        // Commands that ended just before the session did are still being
        // attributed: let their Git reads finish so their events are sent.
        let jobs: Vec<_> = std::mem::take(
            &mut *self.badge_jobs.lock().unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        if !jobs.is_empty()
            && tokio::time::timeout(BADGE_JOBS_SHUTDOWN_GRACE, futures::future::join_all(jobs))
                .await
                .is_err()
        {
            tracing::warn!("badge attribution jobs did not finish before the bridge stopped");
        }

        // Session end for the monitor: every monitored command stops, and
        // each standing stall notification is retracted before this returns.
        if let Some(anti_halting) = self.anti_halting.take() {
            anti_halting.shutdown().await;
        }

        // Clean up socket file (CommandTraceServer also does this in Drop,
        // but we do it explicitly in case the task was aborted)
        #[cfg(unix)]
        let _ = std::fs::remove_file(&self.socket_path);

        info!(
            socket_path = %self.socket_path.display(),
            "Command trace bridge stopped"
        );
    }

    /// Run the command trace server and convert events.
    #[allow(clippy::too_many_arguments)]
    async fn run_server(
        socket_path: PathBuf,
        event_tx: broadcast::Sender<SessionEvent>,
        monitor_input: Option<LiveAntiHaltingInput>,
        agent_commands: Option<tokio::sync::mpsc::UnboundedSender<AgentCommandsInput>>,
        relay: Option<UpstreamRelay>,
        exec_policy: Option<RemovalPolicy>,
        badge: Option<BadgeAttribution>,
        shutdown_rx: oneshot::Receiver<()>,
    ) -> anyhow::Result<()> {
        let mut server = CommandTraceServer::new(&socket_path);
        // The veto is answered by the server itself, ahead of the handler
        // below, so a handler that said yes could never win the race for a
        // destructive command's verdict.
        if let Some(policy) = exec_policy {
            server = server.with_exec_policy(policy);
        }

        // Create the event handler that converts protocol requests to SessionEvents
        let event_tx = Arc::new(event_tx);
        let relay = relay.map(Arc::new);
        let badge = badge.map(Arc::new);
        let handler = move |request: Request| {
            let event_tx = Arc::clone(&event_tx);
            let monitor_input = monitor_input.clone();
            let agent_commands = agent_commands.clone();
            let relay = relay.clone();
            let badge = badge.clone();
            async move {
                if let Some(badge) = &badge {
                    badge.observe(&request);
                }
                // The monitor sees the protocol request itself: it needs the
                // process identity the shim sends as the command id.
                if let Some(monitor_input) = &monitor_input {
                    monitor_input.observe(&request);
                }
                // Only starts and ends place commands; the task is gone only
                // after shutdown.
                if let Some(agent_commands) = &agent_commands {
                    if matches!(request, Request::CommandStart(_) | Request::CommandEnd(_)) {
                        let _ = agent_commands.send(AgentCommandsInput::Request(request.clone()));
                    }
                }
                if let Some(relay) = &relay {
                    relay.forward(&request);
                }
                // Nobody subscribed (a bridge that only feeds the monitor):
                // skip the conversion and its copies of the output.
                let session_event = (event_tx.receiver_count() > 0)
                    .then(|| convert_request_to_session_event(&request))
                    .flatten();
                if let Some(session_event) = session_event {
                    // Broadcast the event - ignore errors (no receivers is not fatal)
                    if let Err(e) = event_tx.send(session_event) {
                        debug!(
                            error = %e,
                            "Failed to broadcast command trace event (no receivers?)"
                        );
                    }
                }

                // Return appropriate response
                match request {
                    Request::Handshake(_) => Some(ah_command_trace_proto::Response::Handshake(
                        ah_command_trace_proto::HandshakeResponse {
                            success: true,
                            error_message: None,
                        },
                    )),
                    // All other message types are notifications (no response expected)
                    Request::CommandStart(_)
                    | Request::CommandChunk(_)
                    | Request::CommandEnd(_)
                    | Request::FileWrite(_)
                    | Request::AllowlistInsert(_)
                    | Request::AllowlistMatchConsume(_)
                    // The exec-time veto is answered by the server ahead of
                    // this handler, from the session's removal policy.
                    | Request::ExecCheck(_) => None,
                }
            }
        };

        // Run the server until shutdown
        server.run(handler, shutdown_rx).await.map_err(|e| anyhow::anyhow!("{}", e))
    }
}

/// A bridge's badge attribution: the observer, where its events go, and its
/// running jobs.
struct BadgeAttribution {
    observer: Arc<ah_command_trace_server::BadgeAttributionObserver>,
    events: tokio::sync::mpsc::UnboundedSender<ah_rest_api_contract::SessionEvent>,
    jobs: BadgeJobs,
}

impl BadgeAttribution {
    /// Feed one trace notification; a qualifying command's end starts its
    /// Git reads on the blocking pool, never on the handler's task (the shim
    /// is waiting on this connection).
    fn observe(&self, request: &Request) {
        let Some(job) = self.observer.observe(request) else {
            return;
        };
        let events = self.events.clone();
        let handle = tokio::task::spawn_blocking(move || {
            for event in job.run() {
                // A closed receiver means the session stopped recording.
                if events.send(event).is_err() {
                    debug!("badge attribution event dropped: the session stopped recording");
                    break;
                }
            }
        });
        let mut jobs = self.jobs.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        jobs.retain(|job| !job.is_finished());
        jobs.push(handle);
    }
}

/// Relays a bridge's trace notifications to another bridge's endpoint, over
/// one connection, in the command-trace framing (a little-endian `u32`
/// length and an SSZ-encoded [`Request`], as the shim writes them).
struct UpstreamRelay {
    frames: tokio::sync::mpsc::Sender<Vec<u8>>,
    dropped: std::sync::atomic::AtomicBool,
}

/// The most notifications queued for the upstream bridge.
const UPSTREAM_RELAY_QUEUE: usize = 1024;

/// How long one connection attempt or one notification's write to the
/// upstream bridge may take. One that takes longer counts as failed: its
/// notification and the connection are dropped and the next notification
/// connects again, so a bridge that stalls for a while loses what came
/// during the stall, not the rest of the session
/// (`specs/Clickable-Identifiers.md` § "When tracing fails").
const UPSTREAM_IO_DEADLINE: std::time::Duration = std::time::Duration::from_secs(5);

impl UpstreamRelay {
    fn start(upstream: PathBuf) -> Self {
        let (frames, mut queued) = tokio::sync::mpsc::channel::<Vec<u8>>(UPSTREAM_RELAY_QUEUE);
        tokio::spawn(async move {
            use tokio::io::AsyncWriteExt as _;
            let mut stream: Option<ah_ipc::BoxedIpcStream> = None;
            let mut unreachable_logged = false;
            let mut stalled_logged = false;
            while let Some(frame) = queued.recv().await {
                if stream.is_none() {
                    let connected =
                        tokio::time::timeout(UPSTREAM_IO_DEADLINE, ah_ipc::connect(&upstream))
                            .await
                            .unwrap_or_else(|_| {
                                Err(std::io::Error::new(
                                    std::io::ErrorKind::TimedOut,
                                    "connecting took longer than the deadline",
                                ))
                            });
                    match connected {
                        Ok(connected) => stream = Some(connected),
                        Err(error) => {
                            if !unreachable_logged {
                                unreachable_logged = true;
                                debug!(
                                    upstream = %upstream.display(),
                                    "cannot reach the upstream command-trace bridge; its \
                                     notifications are dropped until it is: {error}"
                                );
                            }
                            continue;
                        }
                    }
                }
                let Some(connection) = stream.as_mut() else {
                    continue;
                };
                let length = u32::try_from(frame.len()).unwrap_or(u32::MAX).to_le_bytes();
                let written = tokio::time::timeout(UPSTREAM_IO_DEADLINE, async {
                    connection.write_all(&length).await?;
                    connection.write_all(&frame).await?;
                    connection.flush().await
                })
                .await;
                match written {
                    Ok(Ok(())) => {}
                    Ok(Err(_)) => stream = None,
                    Err(_) => {
                        // The bridge stopped reading. Drop the connection (and
                        // the frame it may have taken in part); the next
                        // notification starts a new one.
                        stream = None;
                        if !stalled_logged {
                            stalled_logged = true;
                            tracing::warn!(
                                upstream = %upstream.display(),
                                deadline = ?UPSTREAM_IO_DEADLINE,
                                "the upstream command-trace bridge stopped reading; \
                                 dropping its connection and reconnecting"
                            );
                        }
                    }
                }
            }
        });
        Self {
            frames,
            dropped: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// Queue `request` for the upstream bridge, if it is a notification.
    fn forward(&self, request: &Request) {
        match request {
            Request::CommandStart(_)
            | Request::CommandChunk(_)
            | Request::CommandEnd(_)
            | Request::FileWrite(_) => {}
            Request::Handshake(_)
            | Request::AllowlistInsert(_)
            | Request::AllowlistMatchConsume(_)
            | Request::ExecCheck(_) => return,
        }
        if self.frames.try_send(ah_command_trace_proto::encode_ssz(request)).is_err()
            && !self.dropped.swap(true, std::sync::atomic::Ordering::Relaxed)
        {
            tracing::warn!(
                "the upstream command-trace bridge is behind; dropping notifications for it"
            );
        }
    }
}

impl Drop for CommandTraceBridge {
    fn drop(&mut self) {
        // Signal shutdown if not already done
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }

        // Clean up socket file
        #[cfg(unix)]
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

/// Convert a command trace protocol Request to a SessionEvent.
///
/// This function handles the conversion from the SSZ-based protocol messages
/// to the TUI's SessionEvent types.
///
/// # Arguments
///
/// * `request` - The incoming request from the command trace shim
///
/// # Returns
///
/// The corresponding SessionEvent, or None if the request type doesn't
/// map to a SessionEvent (e.g., Handshake).
pub fn convert_request_to_session_event(request: &Request) -> Option<SessionEvent> {
    match request {
        Request::Handshake(_) => {
            // Handshake is a protocol-level message, not an activity event
            None
        }
        Request::CommandStart(start) => Some(convert_command_start(start)),
        Request::CommandChunk(chunk) => Some(convert_command_chunk(chunk)),
        Request::CommandEnd(end) => Some(convert_command_end(end)),
        Request::FileWrite(file_write) => Some(convert_file_write(file_write)),
        // Allowlist ops are server-owned control messages (handled by the
        // CommandTraceServer's allowlist authority), not activity events.
        Request::AllowlistInsert(_) | Request::AllowlistMatchConsume(_) => None,
        // The exec-time veto is a synchronous control message, not an
        // activity event. @spec specs/Agent-Safety-Prompts.md
        Request::ExecCheck(_) => None,
    }
}

/// Place the agent's commands from the bridge's `CommandStart`s and
/// `CommandEnd`s, in the order the bridge received them, and report them on
/// `setup.events` until the bridge stops.
async fn report_agent_commands(
    setup: AgentCommandsSetup,
    mut requests: tokio::sync::mpsc::UnboundedReceiver<AgentCommandsInput>,
) {
    // The platform's process inspector places a process whose parent's own
    // start was not reported first; nothing here diagnoses anything.
    let engine = ah_hang_diag::HangDiagnosticEngine::for_current_platform(
        ah_hang_diag::EngineConfig::default(),
    );
    let mut commands = AgentCommands::new(setup.agent_host_pid, setup.session_id);
    while let Some(AgentCommandsInput::Request(request)) = requests.recv().await {
        for event in commands.observe(&request, engine.inspector()) {
            // Nobody subscribed is not an error: the consumer may have ended.
            let _ = setup.events.send(event);
        }
    }
}

/// Convert a CommandStart protocol message to a SessionEvent::CommandStart.
pub(crate) fn convert_command_start(start: &CommandStart) -> SessionEvent {
    // Convert execution ID from command_id
    // We use the command_id (u64) as the execution_id string
    let execution_id = start.command_id.to_string();

    // Convert executable and args from bytes to strings
    let executable = String::from_utf8_lossy(&start.executable).to_string();
    let args: Vec<String> =
        start.args.iter().map(|a| String::from_utf8_lossy(a).to_string()).collect();

    // Convert cwd from bytes to string
    let cwd = if start.cwd.is_empty() {
        None
    } else {
        Some(String::from_utf8_lossy(&start.cwd).to_string())
    };

    // Convert timestamp from nanoseconds since Unix epoch
    let ts = convert_ns_to_datetime(start.start_time_ns);

    SessionEvent::CommandStart {
        execution_id,
        executable,
        args,
        pid: start.pid,
        parent_pid: if start.ppid == 0 {
            None
        } else {
            Some(start.ppid)
        },
        cwd,
        ts,
    }
}

/// Convert a CommandChunk protocol message to a SessionEvent::CommandChunk.
fn convert_command_chunk(chunk: &CommandChunk) -> SessionEvent {
    // Convert execution ID from command_id
    let execution_id = chunk.command_id.to_string();

    // stream_type: 0 = stdout, 1 = stderr
    let is_stderr = chunk.stream_type == 1;

    // Convert timestamp from nanoseconds since Unix epoch
    let ts = convert_ns_to_datetime(chunk.timestamp_ns);

    SessionEvent::CommandChunk {
        execution_id,
        data: chunk.data.clone(),
        is_stderr,
        ts,
    }
}

/// Convert a CommandEnd protocol message to a SessionEvent::CommandEnd.
///
/// This function converts the protocol-level CommandEnd message to the
/// SessionEvent variant used by the TUI and other consumers.
pub fn convert_command_end(end: &CommandEnd) -> SessionEvent {
    // Convert execution ID from command_id
    let execution_id = end.command_id.to_string();

    let (exit_code, signal) = end_status(end);

    // Convert timestamp from nanoseconds since Unix epoch
    let ts = convert_ns_to_datetime(end.end_time_ns);

    SessionEvent::CommandEnd {
        execution_id,
        exit_code,
        signal,
        ts,
    }
}

/// A `CommandEnd`'s status as `(exit_code, signal)`: the exit code when the
/// process exited (the protocol's `u32` reinterpreted as the `i32` it was),
/// the signal when one terminated it (`signal == 0` means none).
pub(crate) fn end_status(end: &CommandEnd) -> (Option<i32>, Option<i32>) {
    if end.signal == 0 {
        (Some(end.exit_code as i32), None)
    } else {
        (None, Some(end.signal as i32))
    }
}

/// Convert a FileWrite protocol message to a SessionEvent::FileWrite.
///
/// This function converts file write events from the command trace shim
/// to SessionEvents that can be consumed by the TUI and other components.
/// File write events are captured at the syscall level when the shim
/// intercepts write operations to file descriptors.
pub fn convert_file_write(file_write: &FileWrite) -> SessionEvent {
    // Convert execution ID from command_id
    // A command_id of 0 indicates the write could not be attributed to a specific command
    let execution_id = file_write.command_id.to_string();

    // Convert file path from bytes to string
    // File paths are stored as bytes to handle non-UTF8 paths on Unix systems
    let file_path = String::from_utf8_lossy(&file_write.path).to_string();

    // Convert timestamp from nanoseconds since Unix epoch
    let ts = convert_ns_to_datetime(file_write.timestamp_ns);

    SessionEvent::FileWrite {
        execution_id,
        file_path,
        bytes_written: file_write.bytes_written,
        is_create: file_write.is_create,
        ts,
    }
}

/// Convert nanoseconds since Unix epoch to DateTime<Utc>.
fn convert_ns_to_datetime(ns: u64) -> DateTime<Utc> {
    let secs = (ns / 1_000_000_000) as i64;
    let nsecs = (ns % 1_000_000_000) as u32;
    Utc.timestamp_opt(secs, nsecs).single().unwrap_or_else(Utc::now)
}

/// Create environment variables needed for command trace shim injection.
///
/// Returns a vector of (key, value) pairs that should be set when launching
/// a command under the shim.
///
/// # Arguments
///
/// * `socket_path` - Path to the command trace socket
/// * `shim_path` - Path to the shim library (.so on Linux, .dylib on macOS)
///
/// # Returns
///
/// A vector of environment variable (key, value) pairs.
#[cfg(target_os = "linux")]
pub fn shim_environment_vars(socket_path: &Path, shim_path: &Path) -> Vec<(String, String)> {
    vec![
        (
            "LD_PRELOAD".to_string(),
            shim_path.to_string_lossy().to_string(),
        ),
        (
            "AH_CMDTRACE_SOCKET".to_string(),
            socket_path.to_string_lossy().to_string(),
        ),
    ]
}

/// Create environment variables needed for command trace shim injection
/// (macOS): with the shim and its socket, the directory of the drop-in
/// replacements for the protected system binaries ([`sip_replacement_env`]),
/// so what the agent runs through `/bin/sh` or `/bin/bash` keeps the shim.
#[cfg(target_os = "macos")]
pub fn shim_environment_vars(socket_path: &Path, shim_path: &Path) -> Vec<(String, String)> {
    let mut vars = vec![
        (
            "DYLD_INSERT_LIBRARIES".to_string(),
            shim_path.to_string_lossy().to_string(),
        ),
        (
            "AH_CMDTRACE_SOCKET".to_string(),
            socket_path.to_string_lossy().to_string(),
        ),
    ];
    vars.extend(sip_replacement_env());
    vars
}

/// Create environment variables needed for command trace shim injection (Windows).
#[cfg(target_os = "windows")]
pub fn shim_environment_vars(socket_path: &Path, _shim_path: &Path) -> Vec<(String, String)> {
    vec![(
        "AH_CMDTRACE_SOCKET".to_string(),
        socket_path.to_string_lossy().to_string(),
    )]
}

/// Create environment variables needed for command trace shim injection (fallback).
#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
pub fn shim_environment_vars(socket_path: &Path, _shim_path: &Path) -> Vec<(String, String)> {
    tracing::warn!("Command trace shim not supported on this platform");
    vec![(
        "AH_CMDTRACE_SOCKET".to_string(),
        socket_path.to_string_lossy().to_string(),
    )]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies CommandStart conversion preserves all fields.
    #[test]
    #[serial_test::parallel(env)]
    fn test_convert_command_start() {
        let start = CommandStart {
            command_id: 12345,
            pid: 1000,
            ppid: 999,
            cwd: b"/home/user".to_vec(),
            executable: b"/usr/bin/echo".to_vec(),
            args: vec![b"hello".to_vec(), b"world".to_vec()],
            env: vec![],
            start_time_ns: 1_700_000_000_000_000_000, // Some timestamp
        };

        let event = convert_command_start(&start);

        if let SessionEvent::CommandStart {
            execution_id,
            executable,
            args,
            pid,
            parent_pid,
            cwd,
            ts: _,
        } = event
        {
            assert_eq!(execution_id, "12345");
            assert_eq!(executable, "/usr/bin/echo");
            assert_eq!(args, vec!["hello", "world"]);
            assert_eq!(pid, 1000);
            assert_eq!(parent_pid, Some(999));
            assert_eq!(cwd, Some("/home/user".to_string()));
        } else {
            panic!("Expected CommandStart event");
        }
    }

    /// Verifies CommandChunk conversion preserves stdout/stderr flag.
    #[test]
    #[serial_test::parallel(env)]
    fn test_convert_command_chunk_stdout() {
        let chunk = CommandChunk {
            command_id: 12345,
            stream_type: 0, // stdout
            sequence_no: 1,
            data: b"output data".to_vec(),
            pty_offset: None,
            timestamp_ns: 1_700_000_000_000_000_000,
        };

        let event = convert_command_chunk(&chunk);

        if let SessionEvent::CommandChunk {
            execution_id,
            data,
            is_stderr,
            ts: _,
        } = event
        {
            assert_eq!(execution_id, "12345");
            assert_eq!(data, b"output data".to_vec());
            assert!(!is_stderr);
        } else {
            panic!("Expected CommandChunk event");
        }
    }

    /// Verifies CommandChunk conversion handles stderr correctly.
    #[test]
    #[serial_test::parallel(env)]
    fn test_convert_command_chunk_stderr() {
        let chunk = CommandChunk {
            command_id: 12345,
            stream_type: 1, // stderr
            sequence_no: 1,
            data: b"error data".to_vec(),
            pty_offset: None,
            timestamp_ns: 1_700_000_000_000_000_000,
        };

        let event = convert_command_chunk(&chunk);

        if let SessionEvent::CommandChunk { is_stderr, .. } = event {
            assert!(is_stderr);
        } else {
            panic!("Expected CommandChunk event");
        }
    }

    /// Verifies timestamp conversion from nanoseconds.
    #[test]
    #[serial_test::parallel(env)]
    fn test_convert_ns_to_datetime() {
        use chrono::Datelike;

        // 2023-11-14 22:13:20 UTC in nanoseconds
        let ns = 1_700_000_000_000_000_000u64;
        let dt = convert_ns_to_datetime(ns);

        assert_eq!(dt.year(), 2023);
        assert_eq!(dt.month(), 11);
        assert_eq!(dt.day(), 14);
    }

    /// Verifies CommandStart with no parent PID (ppid=0) maps to None.
    #[test]
    #[serial_test::parallel(env)]
    fn test_convert_command_start_no_parent() {
        let start = CommandStart {
            command_id: 1,
            pid: 1000,
            ppid: 0, // No parent
            cwd: vec![],
            executable: b"/bin/sh".to_vec(),
            args: vec![],
            env: vec![],
            start_time_ns: 0,
        };

        let event = convert_command_start(&start);

        if let SessionEvent::CommandStart {
            parent_pid, cwd, ..
        } = event
        {
            assert!(parent_pid.is_none());
            assert!(cwd.is_none());
        } else {
            panic!("Expected CommandStart event");
        }
    }

    /// Verifies Handshake requests don't produce events.
    #[test]
    #[serial_test::parallel(env)]
    fn test_handshake_not_converted() {
        let handshake = Request::Handshake(ah_command_trace_proto::HandshakeMessage {
            version: b"1.0".to_vec(),
            pid: 1000,
            platform: b"linux".to_vec(),
        });

        let event = convert_request_to_session_event(&handshake);
        assert!(event.is_none());
    }

    /// Verifies CommandEnd conversion with exit code.
    #[test]
    #[serial_test::parallel(env)]
    fn test_convert_command_end_exit_code() {
        let end = CommandEnd {
            command_id: 12345,
            exit_code: 42,
            signal: 0, // No signal
            end_time_ns: 1_700_000_000_000_000_000,
        };

        let event = convert_command_end(&end);

        if let SessionEvent::CommandEnd {
            execution_id,
            exit_code,
            signal,
            ts: _,
        } = event
        {
            assert_eq!(execution_id, "12345");
            assert_eq!(exit_code, Some(42));
            assert!(signal.is_none());
        } else {
            panic!("Expected CommandEnd event");
        }
    }

    /// Verifies CommandEnd conversion with signal termination.
    #[test]
    #[serial_test::parallel(env)]
    fn test_convert_command_end_signal() {
        let end = CommandEnd {
            command_id: 12345,
            exit_code: 0,
            signal: 9, // SIGKILL
            end_time_ns: 1_700_000_000_000_000_000,
        };

        let event = convert_command_end(&end);

        if let SessionEvent::CommandEnd {
            execution_id,
            exit_code,
            signal,
            ts: _,
        } = event
        {
            assert_eq!(execution_id, "12345");
            assert!(exit_code.is_none()); // Signal termination
            assert_eq!(signal, Some(9));
        } else {
            panic!("Expected CommandEnd event");
        }
    }

    /// Verifies FileWrite conversion with file creation.
    #[test]
    #[serial_test::parallel(env)]
    fn test_convert_file_write_create() {
        let file_write = ah_command_trace_proto::FileWrite {
            command_id: 12345,
            path: b"/home/user/test.txt".to_vec(),
            bytes_written: 1024,
            is_create: true,
            timestamp_ns: 1_700_000_000_000_000_000,
        };

        let event = convert_file_write(&file_write);

        if let SessionEvent::FileWrite {
            execution_id,
            file_path,
            bytes_written,
            is_create,
            ts: _,
        } = event
        {
            assert_eq!(execution_id, "12345");
            assert_eq!(file_path, "/home/user/test.txt");
            assert_eq!(bytes_written, 1024);
            assert!(is_create);
        } else {
            panic!("Expected FileWrite event");
        }
    }

    /// Verifies FileWrite conversion with file modification.
    #[test]
    #[serial_test::parallel(env)]
    fn test_convert_file_write_modify() {
        let file_write = ah_command_trace_proto::FileWrite {
            command_id: 54321,
            path: b"/var/log/app.log".to_vec(),
            bytes_written: 256,
            is_create: false,
            timestamp_ns: 1_700_000_000_000_000_000,
        };

        let event = convert_file_write(&file_write);

        if let SessionEvent::FileWrite {
            execution_id,
            file_path,
            bytes_written,
            is_create,
            ts: _,
        } = event
        {
            assert_eq!(execution_id, "54321");
            assert_eq!(file_path, "/var/log/app.log");
            assert_eq!(bytes_written, 256);
            assert!(!is_create);
        } else {
            panic!("Expected FileWrite event");
        }
    }

    /// Verifies FileWrite conversion with unattributed write (command_id=0).
    #[test]
    #[serial_test::parallel(env)]
    fn test_convert_file_write_unattributed() {
        let file_write = ah_command_trace_proto::FileWrite {
            command_id: 0, // Unattributed write
            path: b"/tmp/data".to_vec(),
            bytes_written: 512,
            is_create: true,
            timestamp_ns: 1_700_000_000_000_000_000,
        };

        let event = convert_file_write(&file_write);

        if let SessionEvent::FileWrite {
            execution_id,
            file_path,
            bytes_written,
            is_create,
            ts: _,
        } = event
        {
            assert_eq!(execution_id, "0"); // Unattributed
            assert_eq!(file_path, "/tmp/data");
            assert_eq!(bytes_written, 512);
            assert!(is_create);
        } else {
            panic!("Expected FileWrite event");
        }
    }

    /// Verifies FileWrite request is correctly converted to SessionEvent.
    #[test]
    #[serial_test::parallel(env)]
    fn test_convert_request_file_write() {
        let file_write = ah_command_trace_proto::FileWrite {
            command_id: 99,
            path: b"/home/test/file.rs".to_vec(),
            bytes_written: 2048,
            is_create: false,
            timestamp_ns: 1_700_000_000_000_000_000,
        };

        let request = Request::FileWrite(file_write);
        let event = convert_request_to_session_event(&request);

        assert!(event.is_some());
        if let Some(SessionEvent::FileWrite { execution_id, .. }) = event {
            assert_eq!(execution_id, "99");
        } else {
            panic!("Expected FileWrite SessionEvent");
        }
    }

    /// Verifies CommandEnd request is correctly converted to SessionEvent.
    #[test]
    #[serial_test::parallel(env)]
    fn test_convert_request_command_end() {
        let end = CommandEnd {
            command_id: 100,
            exit_code: 0,
            signal: 0,
            end_time_ns: 1_700_000_000_000_000_000,
        };

        let request = Request::CommandEnd(end);
        let event = convert_request_to_session_event(&request);

        assert!(event.is_some());
        if let Some(SessionEvent::CommandEnd {
            execution_id,
            exit_code,
            ..
        }) = event
        {
            assert_eq!(execution_id, "100");
            assert_eq!(exit_code, Some(0));
        } else {
            panic!("Expected CommandEnd SessionEvent");
        }
    }

    /// M10: the live Anti-Halting Monitor behind the bridge, driven through
    /// the real command-trace protocol (framed SSZ requests on the bridge's
    /// socket, exactly what the shim writes) about real processes.
    #[cfg(unix)]
    mod anti_halting {
        use super::*;
        use ah_command_trace_proto::{CommandEnd, CommandStart, command_id_for_pid, encode_ssz};
        use ah_command_trace_server::anti_halting::AntiHaltingConfig;
        use ah_notification_routing::{
            AdmissionAllowlist, AgentEventQueue, AgentSessionProgress, AntiHaltingChannel,
            NO_EVENT_SEEN, NotificationEvent, NotificationStore, STALL_CONCLUDED,
            register_anti_halting_producer,
        };
        use ah_process_output::ReliableOutput;
        use ah_rest_api_contract::SessionEvent as RecordedSessionEvent;
        use std::io::{BufRead, Write as _};
        use std::sync::Mutex;
        use std::time::{Duration, Instant};
        use tokio::io::AsyncWriteExt as _;
        use tokio::sync::mpsc;

        const ORG: &str = "org-live";

        /// Per-test log file, named (with its size) in every assertion
        /// message.
        pub(super) struct TestLog {
            path: PathBuf,
            file: std::fs::File,
        }

        impl TestLog {
            pub(super) fn new(test: &str) -> Self {
                let dir = std::env::temp_dir().join("ah-agents-test-logs");
                std::fs::create_dir_all(&dir).expect("create test log dir");
                let nanos = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|elapsed| elapsed.as_nanos())
                    .unwrap_or(0);
                let path = dir.join(format!("{test}-{}-{nanos}.log", std::process::id()));
                let file = std::fs::File::create(&path).expect("create test log");
                Self { path, file }
            }

            pub(super) fn line(&mut self, message: impl AsRef<str>) {
                let _ = writeln!(self.file, "{}", message.as_ref());
            }
        }

        impl std::fmt::Display for TestLog {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
                write!(f, "log={} ({size} bytes)", self.path.display())
            }
        }

        /// A real shell running a command, in its own process group, torn
        /// down with everything it started when dropped — or when the test
        /// process is sent a termination signal (a test runner's timeout),
        /// which no longer reaches a shell outside the test's process group
        /// (see `ah_test_process_tree`).
        pub(super) struct ShellCommand {
            _tree: ah_test_process_tree::ProcessTree,
            pid: u32,
            pub(super) script: String,
        }

        impl ShellCommand {
            pub(super) fn spawn(script: &str) -> Self {
                let mut tree = ah_test_process_tree::ProcessTree::new("command_trace_bridge");
                let pid = tree
                    .spawn(
                        std::process::Command::new("/bin/sh")
                            .args(["-c", script])
                            .stdin(std::process::Stdio::null())
                            .stdout(std::process::Stdio::null())
                            .stderr(std::process::Stdio::null()),
                    )
                    .expect("spawn a shell command")
                    .id();
                Self {
                    _tree: tree,
                    pid,
                    script: script.to_string(),
                }
            }

            pub(super) fn pid(&self) -> u32 {
                self.pid
            }

            /// The `CommandStart` the shim reports for this command: the
            /// shell on its command string, named by its pid.
            pub(super) fn start(&self) -> Request {
                Request::CommandStart(CommandStart {
                    command_id: command_id_for_pid(self.pid()),
                    pid: self.pid(),
                    ppid: std::process::id(),
                    cwd: b"/tmp".to_vec(),
                    executable: b"/bin/sh".to_vec(),
                    args: vec![
                        b"sh".to_vec(),
                        b"-c".to_vec(),
                        self.script.clone().into_bytes(),
                    ],
                    env: vec![],
                    start_time_ns: 0,
                })
            }

            /// The `CommandEnd` the shim reports for this command.
            pub(super) fn end(&self, exit_code: u32) -> Request {
                Request::CommandEnd(CommandEnd {
                    command_id: command_id_for_pid(self.pid()),
                    exit_code,
                    signal: 0,
                    end_time_ns: 0,
                })
            }
        }

        /// A short socket path (Unix socket paths are bounded) in a fresh
        /// directory.
        pub(super) fn socket_dir() -> tempfile::TempDir {
            tempfile::Builder::new().prefix("ahb").tempdir().expect("socket dir")
        }

        /// Send `requests`, framed as the shim frames them, over one
        /// connection to the bridge.
        pub(super) async fn send(socket: &Path, requests: &[Request]) {
            let deadline = Instant::now() + Duration::from_secs(10);
            let mut stream = loop {
                match ah_ipc::connect(socket).await {
                    Ok(stream) => break stream,
                    Err(error) if Instant::now() < deadline => {
                        let _ = error;
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                    Err(error) => panic!("connect to the bridge at {}: {error}", socket.display()),
                }
            };
            for request in requests {
                let body = encode_ssz(request);
                let len = u32::try_from(body.len()).expect("frame length");
                stream.write_all(&len.to_le_bytes()).await.expect("write frame length");
                stream.write_all(&body).await.expect("write frame");
            }
            stream.flush().await.expect("flush");
            // Let the server read everything before the connection closes.
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        /// A monitor configuration that concludes a sleeping command fast:
        /// a 300 ms deadline, no extensions (so the ladder concludes on the
        /// first diagnosis), a 2 s diagnostic budget, checks every 50 ms.
        pub(super) fn fast_config(evidence: &Path) -> AntiHaltingConfig {
            AntiHaltingConfig::default()
                .with_initial_timeout(Duration::from_millis(300))
                .with_max_timeout_extensions(0)
                .with_sampling_interval(Duration::from_millis(50))
                .with_evidence_dir(evidence)
                .with_diagnostics(ah_command_trace_server::anti_halting::DiagnosticsConfig {
                    budget: Duration::from_secs(2),
                    ..Default::default()
                })
        }

        /// The evidence bundles persisted under `dir`.
        pub(super) fn bundles(dir: &Path) -> Vec<PathBuf> {
            let mut found = Vec::new();
            let mut pending = vec![dir.to_path_buf()];
            while let Some(dir) = pending.pop() {
                let Ok(entries) = std::fs::read_dir(&dir) else {
                    continue;
                };
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.is_dir() {
                        pending.push(path);
                    } else if path.extension().is_some_and(|ext| ext == "json") {
                        found.push(path);
                    }
                }
            }
            found
        }

        /// Poll `condition` every 50 ms for up to `within`.
        pub(super) async fn eventually<T>(
            within: Duration,
            mut condition: impl FnMut() -> Option<T>,
        ) -> Option<T> {
            let deadline = Instant::now() + within;
            loop {
                if let Some(value) = condition() {
                    return Some(value);
                }
                if Instant::now() >= deadline {
                    return None;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }

        /// A daemon database with the session `ah agent notifications` reads (its
        /// `sessions` row) and the notification queue, migrated.
        pub(super) struct SessionDatabase {
            pub(super) dir: tempfile::TempDir,
            pub(super) store: NotificationStore,
            pub(super) session_id: String,
        }

        impl SessionDatabase {
            pub(super) async fn new(session_id: &str) -> Self {
                let dir = tempfile::tempdir().expect("daemon home");
                let path = dir.path().join("daemon.sqlite");
                let url = format!("sqlite:{}", path.display());
                drop(
                    ah_local_db::Database::open(&url, &Default::default())
                        .await
                        .expect("migrate the daemon database"),
                );
                let store = NotificationStore::open_at_url(&url)
                    .await
                    .expect("migrate the notification queue");
                sqlx::query(
                    "INSERT INTO sessions (id, status, started_at, org_id) VALUES (?, 'running', ?, ?)",
                )
                .bind(session_id)
                .bind("2026-10-17T00:00:00.000Z")
                .bind(ORG)
                .execute(store.pool())
                .await
                .expect("record the session");
                Self {
                    dir,
                    store,
                    session_id: session_id.to_string(),
                }
            }

            pub(super) fn path(&self) -> PathBuf {
                self.dir.path().join("daemon.sqlite")
            }

            /// The queue as a producer that runs the monitor arms it.
            pub(super) fn queue(&self) -> AgentEventQueue {
                let mut allowlist = AdmissionAllowlist::new();
                register_anti_halting_producer(&mut allowlist);
                AgentEventQueue::new(self.store.pool().clone(), allowlist)
            }

            /// M7's class-1 producer for the session's own commands.
            pub(super) fn channel(&self) -> AntiHaltingChannel {
                AntiHaltingChannel::new(
                    AgentSessionProgress::new(self.queue(), "executor:test"),
                    ORG,
                    &self.session_id,
                    &self.session_id,
                )
            }

            pub(super) async fn events(&self) -> Vec<NotificationEvent> {
                self.queue()
                    .read_from(ORG, &self.session_id, NO_EVENT_SEEN)
                    .await
                    .expect("read the session's queue")
            }

            pub(super) async fn complete(&self) {
                sqlx::query("UPDATE sessions SET status = 'completed' WHERE id = ?")
                    .bind(&self.session_id)
                    .execute(self.store.pool())
                    .await
                    .expect("complete the session");
            }
        }

        /// Streaming `CommandStart` → stall intervention → qualifying
        /// `CommandEnd { exit_code: 0 }` through the bridge opens a
        /// `StallIncident` at the conclusion and emits
        /// `SessionEvent::AntiHaltingResumeConfirmed` when the stalled
        /// command recovers — which the prevented-halts derivation counts as
        /// one `anti_halting` prevented halt.
        ///
        /// The conclusion alone is not a recovery (nothing is emitted while
        /// the command stays stuck), and a second end of the same command
        /// (the shim reports it from the exit hook and again from the
        /// parent's `wait`) does not count twice.
        ///
        /// @tag anti-halting
        /// @tag agent-notification-channel
        /// @tag integration
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        #[serial_test::parallel(env)]
        async fn test_command_trace_bridge_drives_monitor_and_emits_resume_confirmed() {
            let mut log =
                TestLog::new("test_command_trace_bridge_drives_monitor_and_emits_resume_confirmed");
            let evidence = tempfile::tempdir().expect("evidence dir");
            let sockets = socket_dir();
            let socket = sockets.path().join("b.sock");
            let (recorded_tx, mut recorded) = mpsc::unbounded_channel::<RecordedSessionEvent>();
            let (event_tx, _) = broadcast::channel(256);
            let setup = LiveAntiHaltingSetup::new(fast_config(evidence.path()), "ses_resume")
                .with_session_events(recorded_tx);
            let bridge = CommandTraceBridge::start(
                CommandTraceBridgeConfig::new(&socket).with_anti_halting(setup),
                event_tx,
            )
            .await
            .expect("start the bridge");
            assert!(bridge.anti_halting().is_some(), "{log}");

            let stuck = ShellCommand::spawn("sleep 600; :");
            send(&socket, &[stuck.start()]).await;

            // The stall intervention: the monitor concludes (and persists
            // the evidence it concluded on).
            let concluded =
                eventually(Duration::from_secs(30), || bundles(evidence.path()).pop()).await;
            log.line(format!("bundle: {concluded:?}"));
            assert!(
                concluded.is_some(),
                "the stalled command was concluded: {log}"
            );
            tokio::time::sleep(Duration::from_millis(300)).await;
            let premature = recorded.try_recv().ok();
            log.line(format!("before the recovery: {premature:?}"));
            assert!(
                premature.is_none(),
                "a conclusion is not a recovery; nothing is emitted while the command is stuck: \
                 {log}"
            );

            // The qualifying recovery: the stalled command exits 0 — twice
            // reported, as the shim does.
            send(&socket, &[stuck.end(0), stuck.end(0)]).await;
            let resumed = tokio::time::timeout(Duration::from_secs(10), recorded.recv())
                .await
                .ok()
                .flatten();
            log.line(format!("resumed: {resumed:?}"));
            let Some(resumed) = resumed else {
                panic!("the recovery emits AntiHaltingResumeConfirmed: {log}");
            };
            match &resumed {
                RecordedSessionEvent::AntiHaltingResumeConfirmed(event) => {
                    let intervention = String::from_utf8_lossy(&event.intervention_id);
                    assert!(
                        intervention.starts_with("intervention-"),
                        "the incident opened at the conclusion is closed: {log}"
                    );
                }
                other => panic!("expected AntiHaltingResumeConfirmed, got {other:?}: {log}"),
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
            let mut events = vec![resumed];
            while let Ok(extra) = recorded.try_recv() {
                events.push(extra);
            }
            log.line(format!("recorded: {events:?}"));
            assert_eq!(events.len(), 1, "one incident, one recovery: {log}");

            // The derivation the analytics pipeline runs counts it.
            let mut processor = ah_analytics::MetricProcessor::empty();
            processor.register(Box::new(ah_analytics::PreventedHaltsDerivation::new()));
            let mut store = ah_analytics::AnalyticsStore::new();
            processor.process(
                &ah_analytics::SessionContext::new("ses_resume"),
                &events,
                &mut store,
            );
            // It lands in the leaf of the stall type the monitor diagnosed
            // (`specs/Prevented-Halts-Metric.md` § "Leaf counters and their
            // names"), which is a `stall.*` leaf.
            let leaf = match &events[0] {
                RecordedSessionEvent::AntiHaltingResumeConfirmed(event) => {
                    ah_analytics::prevented_halts::leaf::for_stall_type(&String::from_utf8_lossy(
                        &event.stall_type,
                    ))
                }
                other => panic!("expected AntiHaltingResumeConfirmed, got {other:?}: {log}"),
            };
            assert_eq!(
                leaf.group,
                ah_analytics::prevented_halts::leaf::GROUP_STALL,
                "a diagnosed stall: {log}"
            );
            let counted = store.counter(
                &ah_analytics::Scope::Session("ses_resume".to_string()),
                &ah_analytics::Metric::PreventedHalt,
                &ah_analytics::prevented_halts::leaf::counter_bucket(leaf.key),
            );
            assert_eq!(counted, 1, "one prevented halt, in {}: {log}", leaf.key);

            bridge.shutdown().await;
        }

        /// The read side of a real `ah agent notifications` process: every line it
        /// prints, as it prints it.
        struct MonitorReader {
            child: std::process::Child,
            lines: std::sync::Arc<Mutex<Vec<String>>>,
            reader: Option<std::thread::JoinHandle<()>>,
        }

        impl MonitorReader {
            fn spawn(ah: &Path, database: &SessionDatabase) -> Self {
                let mut child = std::process::Command::new(ah)
                    .args([
                        "agent",
                        "monitor",
                        "--session",
                        &database.session_id,
                        "--database",
                    ])
                    .arg(database.path())
                    .env("AH_HOME", database.dir.path())
                    .env("AH_TENANT_ID", ORG)
                    .env_remove("AH_SESSION_ID")
                    .env_remove("AH_DAEMON_DB_PATH")
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::null())
                    .spawn()
                    .expect("spawn ah agent notifications");
                let stdout = child.stdout.take().expect("monitor stdout");
                let lines = std::sync::Arc::new(Mutex::new(Vec::new()));
                let sink = std::sync::Arc::clone(&lines);
                let reader = std::thread::spawn(move || {
                    for line in std::io::BufReader::new(stdout).lines().map_while(Result::ok) {
                        sink.lock().unwrap_or_else(|p| p.into_inner()).push(line);
                    }
                });
                Self {
                    child,
                    lines,
                    reader: Some(reader),
                }
            }

            fn events(&self) -> Vec<serde_json::Value> {
                self.lines
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .iter()
                    .filter_map(|line| serde_json::from_str(line).ok())
                    .collect()
            }

            /// Wait for the monitor to exit on its own (the session ended).
            fn finish(mut self, within: Duration) -> Vec<serde_json::Value> {
                let deadline = Instant::now() + within;
                while Instant::now() < deadline {
                    if let Ok(Some(_)) = self.child.try_wait() {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                let _ = self.child.kill();
                let _ = self.child.wait();
                if let Some(reader) = self.reader.take() {
                    let _ = reader.join();
                }
                self.events()
            }
        }

        impl Drop for MonitorReader {
            fn drop(&mut self) {
                let _ = self.child.kill();
                let _ = self.child.wait();
            }
        }

        /// A command that stalls under the bridge with the monitor live
        /// publishes **exactly one** `stall.concluded` into the session's
        /// queue — read back by a real `ah agent notifications` process — whose
        /// `follow_up` resolves, through the real `ah agent evidence show`,
        /// to the bundle the monitor persisted. Nothing is published while
        /// the ladder escalates (the bundle records the levels the ladder
        /// ran, and the queue holds the conclusion and its retraction and
        /// nothing else), and the line is retracted when the command ends.
        ///
        /// @tag anti-halting
        /// @tag agent-notification-channel
        /// @tag integration
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        #[serial_test::parallel(env)]
        async fn test_live_monitor_conclusion_reaches_the_session_queue() {
            let mut log = TestLog::new("test_live_monitor_conclusion_reaches_the_session_queue");
            // The workspace `ah` binary (`ah agent notifications`, `ah agent
            // evidence show`) is located the standard way, and before anything
            // is started: when it has not been built the test stops here with
            // the lookup's own instructions rather than part-way through.
            let ah = ah_test_paths::require_executable("ah");
            let database = SessionDatabase::new("ses_live_queue").await;
            let evidence = tempfile::tempdir().expect("evidence dir");
            let sockets = socket_dir();
            let socket = sockets.path().join("b.sock");
            let (event_tx, _) = broadcast::channel(256);
            let setup = LiveAntiHaltingSetup::new(fast_config(evidence.path()), "ses_live_queue")
                .with_channel(database.channel());
            let bridge = CommandTraceBridge::start(
                CommandTraceBridgeConfig::new(&socket).with_anti_halting(setup),
                event_tx,
            )
            .await
            .expect("start the bridge");
            let monitor = MonitorReader::spawn(&ah, &database);

            let stuck = ShellCommand::spawn("sleep 600; :");
            send(&socket, &[stuck.start()]).await;

            // The monitor's reader prints the conclusion.
            let first = eventually(Duration::from_secs(40), || {
                monitor.events().into_iter().next()
            })
            .await;
            log.line(format!("first line: {first:?}"));
            let Some(first) = first else {
                panic!("ah agent notifications printed the stall's conclusion: {log}");
            };
            assert_eq!(first["kind"], STALL_CONCLUDED, "{log}");
            assert_eq!(first["retracted"], false, "{log}");
            let summary = first["summary"].as_str().unwrap_or_default().to_string();
            assert!(
                summary.contains(&format!("command pid {}", stuck.pid())),
                "the line is about the stalled command: {summary} {log}"
            );

            // The follow_up resolves to the persisted bundle.
            let follow_up = first["follow_up"].as_str().expect("a follow_up").to_string();
            let argv = shell_words::split(&follow_up).expect("a runnable follow_up");
            assert_eq!(&argv[..4], ["ah", "agent", "evidence", "show"], "{log}");
            let bundle_path = PathBuf::from(&argv[4]);
            assert!(
                bundle_path.starts_with(evidence.path()) && bundle_path.is_file(),
                "the reference is the bundle the monitor persisted: {follow_up} {log}"
            );
            let bundle: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&bundle_path).expect("read the bundle"))
                    .expect("a JSON bundle");
            let levels = bundle["levels"].as_array().map_or(0, Vec::len);
            log.line(format!("bundle levels: {}", bundle["levels"]));
            assert!(
                levels >= 2,
                "the ladder escalated through several levels before concluding: {log}"
            );
            let shown = std::process::Command::new(&ah)
                .args(&argv[1..])
                .env("AH_HOME", database.dir.path())
                .reliable_output()
                .expect("run ah agent evidence show");
            let shown_text = String::from_utf8_lossy(&shown.stdout).into_owned();
            log.line(format!(
                "evidence show: status={:?}\n{shown_text}\nstderr={}",
                shown.status,
                String::from_utf8_lossy(&shown.stderr)
            ));
            assert!(shown.status.success(), "{log}");
            let diagnosis_id = bundle["diagnosis_id"].as_str().expect("diagnosis id");
            assert!(
                shown_text.contains(diagnosis_id) && summary.contains(diagnosis_id),
                "the summary and the shown bundle name the same diagnosis: {log}"
            );

            // The command ends: the standing line is retracted.
            send(&socket, &[stuck.end(0)]).await;
            let retracted = eventually(Duration::from_secs(10), || {
                monitor.events().into_iter().nth(1)
            })
            .await;
            log.line(format!("second line: {retracted:?}"));
            let Some(retracted) = retracted else {
                panic!("ending the command retracts the conclusion: {log}");
            };
            assert_eq!(retracted["supersedes"], first["id"], "{log}");

            bridge.shutdown().await;
            database.complete().await;
            let lines = monitor.finish(Duration::from_secs(10));
            log.line(format!("all lines: {lines:#?}"));
            let queue = database.events().await;
            log.line(format!("queue: {queue:#?}"));
            assert_eq!(
                lines.len(),
                2,
                "exactly the conclusion and its retraction reached the reader: {log}"
            );
            assert_eq!(
                queue.len(),
                2,
                "nothing but the conclusion and its retraction was ever published: {log}"
            );
            assert_eq!(queue[0].kind.as_str(), STALL_CONCLUDED, "{log}");
            assert!(queue[0].retracted, "{log}");
            assert_eq!(queue[1].supersedes, Some(queue[0].id), "{log}");
        }

        /// Two commands run concurrently, each under its own monitor: the
        /// one that stalls is concluded (one line, for its pid), the one that
        /// keeps doing file I/O is extended and never concluded, and its
        /// normal end neither retracts the other's line nor counts as the
        /// stall recovering (it was already running when the stall was
        /// concluded). A command the agent starts **after** the conclusion
        /// that succeeds does confirm the incident.
        ///
        /// @tag anti-halting
        /// @tag integration
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        #[serial_test::parallel(env)]
        async fn test_live_monitor_tracks_concurrent_commands_independently() {
            let mut log =
                TestLog::new("test_live_monitor_tracks_concurrent_commands_independently");
            let database = SessionDatabase::new("ses_concurrent").await;
            let evidence = tempfile::tempdir().expect("evidence dir");
            let scratch = tempfile::tempdir().expect("scratch dir");
            let sockets = socket_dir();
            let socket = sockets.path().join("b.sock");
            let (recorded_tx, mut recorded) = mpsc::unbounded_channel::<RecordedSessionEvent>();
            let (event_tx, _) = broadcast::channel(256);
            // Progress extends a deadline here (up to 100 times).
            let config = fast_config(evidence.path())
                .with_max_timeout_extensions(100)
                .with_extension_increment(Duration::from_millis(500));
            let setup = LiveAntiHaltingSetup::new(config, "ses_concurrent")
                .with_channel(database.channel())
                .with_session_events(recorded_tx);
            let bridge = CommandTraceBridge::start(
                CommandTraceBridgeConfig::new(&socket).with_anti_halting(setup),
                event_tx,
            )
            .await
            .expect("start the bridge");

            let stuck = ShellCommand::spawn("sleep 600; :");
            // Rewrites a 64 KiB file over and over from the shell itself (a
            // builtin, so the writing process is the long-lived command the
            // engine samples).
            let busy = ShellCommand::spawn(&format!(
                "while :; do printf '%065536d' 0 > '{}'; done",
                scratch.path().join("busy.bin").display()
            ));
            send(&socket, &[stuck.start(), busy.start()]).await;

            let concluded = eventually(Duration::from_secs(40), || {
                let bundles = bundles(evidence.path());
                (!bundles.is_empty()).then_some(bundles)
            })
            .await;
            log.line(format!("bundles: {concluded:?}"));
            assert!(
                concluded.is_some(),
                "the stalled command was concluded: {log}"
            );
            // Several more diagnoses of the busy command happen meanwhile.
            tokio::time::sleep(Duration::from_secs(4)).await;
            for bundle in bundles(evidence.path()) {
                log.line(format!(
                    "{}:\n{}",
                    bundle.display(),
                    std::fs::read_to_string(&bundle).unwrap_or_default()
                ));
            }
            let events = database.events().await;
            log.line(format!("queue after the conclusion: {events:#?}"));
            assert_eq!(
                events.len(),
                1,
                "one line, for the stalled command only: {log}"
            );
            assert!(
                events[0].summary.contains(&format!("command pid {}", stuck.pid())),
                "{log}"
            );
            assert_eq!(
                bundles(evidence.path()).len(),
                1,
                "the progressing command was never concluded: {log}"
            );

            // The concurrent command ends normally: nothing retracted, no
            // recovery.
            send(&socket, &[busy.end(0)]).await;
            tokio::time::sleep(Duration::from_millis(500)).await;
            let events = database.events().await;
            log.line(format!("queue after the busy command ended: {events:#?}"));
            assert_eq!(events.len(), 1, "{log}");
            assert!(
                !events[0].retracted,
                "another command's end retracts nothing: {log}"
            );
            assert!(
                recorded.try_recv().is_err(),
                "a command already running at the conclusion is not the recovery: {log}"
            );

            // A command started after the conclusion succeeds: recovery.
            let next = ShellCommand::spawn("sleep 600; :");
            send(&socket, &[next.start()]).await;
            tokio::time::sleep(Duration::from_millis(100)).await;
            send(&socket, &[next.end(0)]).await;
            let resumed = tokio::time::timeout(Duration::from_secs(10), recorded.recv())
                .await
                .ok()
                .flatten();
            log.line(format!("resumed: {resumed:?}"));
            assert!(
                matches!(
                    resumed,
                    Some(RecordedSessionEvent::AntiHaltingResumeConfirmed(_))
                ),
                "work started after the conclusion succeeding is the recovery: {log}"
            );

            // The stalled command ends: its line is retracted.
            send(&socket, &[stuck.end(1)]).await;
            let deadline = Instant::now() + Duration::from_secs(10);
            let retracted = loop {
                let found =
                    database.events().await.into_iter().find(|event| event.supersedes.is_some());
                if found.is_some() || Instant::now() >= deadline {
                    break found;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            };
            log.line(format!("retraction: {retracted:?}"));
            assert!(retracted.is_some(), "{log}");
            bridge.shutdown().await;
        }

        /// A bridge whose launcher already set up a command-trace endpoint
        /// for the session (the REST executor's own bridge) relays every
        /// trace notification to it: the recorder's socket does not shadow
        /// the executor's.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        #[serial_test::parallel(env)]
        async fn test_bridge_relays_notifications_to_an_upstream_bridge() {
            let log = TestLog::new("test_bridge_relays_notifications_to_an_upstream_bridge");
            let sockets = socket_dir();
            let upstream_socket = sockets.path().join("u.sock");
            let upstream = ah_command_trace_server::test_utils::TestServer::new(&upstream_socket);
            let received = upstream.clone();
            let upstream_task = tokio::spawn(async move { upstream.run().await });
            let socket = sockets.path().join("b.sock");
            let (event_tx, _) = broadcast::channel(16);
            let bridge = CommandTraceBridge::start(
                CommandTraceBridgeConfig::new(&socket).with_upstream(&upstream_socket),
                event_tx,
            )
            .await
            .expect("start the bridge");
            let command = ShellCommand::spawn("true");
            send(&socket, &[command.start(), command.end(0)]).await;
            let deadline = Instant::now() + Duration::from_secs(10);
            let relayed = loop {
                let requests = received.get_requests().await;
                if requests.len() >= 2 || Instant::now() >= deadline {
                    break requests;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            };
            bridge.shutdown().await;
            upstream_task.abort();
            assert!(
                relayed.iter().any(|request| matches!(request, Request::CommandStart(start) if start.pid == command.pid()))
                    && relayed.iter().any(|request| matches!(request, Request::CommandEnd(_))),
                "the upstream bridge receives the start and the end: {relayed:#?} {log}"
            );
        }

        // Tracing failures upstream (`specs/Clickable-Identifiers.md` § "When
        // tracing fails"): a tracing outage never blocks or fails the agent's
        // command. These drive the recorder's bridge as the shim does, over
        // real Unix sockets, against a real upstream endpoint that is missing,
        // stalled (a listener that accepts and never reads) or healthy (the
        // command-trace server's own test server). Nothing is mocked; the
        // bridge is the component the recorder runs (`ah agent record`
        // starts it with `with_upstream` when `AH_CMDTRACE_SOCKET` names a
        // launcher's bridge), driven alone so the test can time the shim's
        // side and read exactly what reached upstream.

        /// The frames a shim sends for one command that prints `count`
        /// output chunks of `size` bytes, numbered from `first` in their
        /// first eight bytes: a start, the chunks, an end.
        fn numbered_output(
            command: &ShellCommand,
            first: usize,
            count: usize,
            size: usize,
        ) -> Vec<Request> {
            let mut frames = vec![command.start()];
            for index in first..first + count {
                let mut data = format!("{index:08}").into_bytes();
                data.resize(size.max(8), b'.');
                frames.push(Request::CommandChunk(CommandChunk {
                    command_id: command_id_for_pid(command.pid()),
                    stream_type: 0,
                    sequence_no: index as u64,
                    data,
                    pty_offset: None,
                    timestamp_ns: 0,
                }));
            }
            frames.push(command.end(0));
            frames
        }

        /// The output-chunk numbers among `requests`, in the order they came.
        fn chunk_numbers(requests: &[Request]) -> Vec<usize> {
            requests
                .iter()
                .filter_map(|request| match request {
                    Request::CommandChunk(chunk) => std::str::from_utf8(&chunk.data[..8])
                        .ok()
                        .and_then(|digits| digits.parse().ok()),
                    _ => None,
                })
                .collect()
        }

        /// How long the shim may take to hand a whole command's output to
        /// the bridge. Far above what the sends cost; a relay that made the
        /// shim wait for a missing or stalled upstream would not finish.
        const SHIM_SEND_BOUND: Duration = Duration::from_secs(20);

        /// Send `frames` as the shim would and count the output events the
        /// bridge makes from them, within [`SHIM_SEND_BOUND`].
        async fn shim_sends_within_bound(
            socket: &Path,
            frames: &[Request],
            events: &mut broadcast::Receiver<SessionEvent>,
            log: &TestLog,
        ) -> usize {
            let started = Instant::now();
            let sent = tokio::time::timeout(SHIM_SEND_BOUND, send(socket, frames)).await;
            assert!(
                sent.is_ok(),
                "the shim's sends must not wait on the upstream bridge \
                 (still sending after {:?}) {log}",
                started.elapsed()
            );
            let mut seen = 0;
            while let Ok(Ok(event)) =
                tokio::time::timeout(Duration::from_secs(2), events.recv()).await
            {
                if matches!(event, SessionEvent::CommandChunk { .. }) {
                    seen += 1;
                }
            }
            seen
        }

        /// An upstream bridge nobody listens for: the shim is never held, the
        /// recorder's own events all arrive, and the next notification after
        /// the upstream appears connects and is relayed.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        #[serial_test::parallel(env)]
        async fn test_relay_to_an_unreachable_upstream_never_holds_the_shim() {
            let log = TestLog::new("test_relay_to_an_unreachable_upstream_never_holds_the_shim");
            let sockets = socket_dir();
            let upstream_socket = sockets.path().join("u.sock");
            let socket = sockets.path().join("b.sock");
            let (event_tx, mut events) = {
                let (tx, _) = broadcast::channel(4096);
                let rx = tx.subscribe();
                (tx, rx)
            };
            let bridge = CommandTraceBridge::start(
                CommandTraceBridgeConfig::new(&socket).with_upstream(&upstream_socket),
                event_tx,
            )
            .await
            .expect("start the bridge");
            let command = ShellCommand::spawn("true");
            let frames = numbered_output(&command, 0, 500, 64);
            let seen = shim_sends_within_bound(&socket, &frames, &mut events, &log).await;
            assert_eq!(
                seen, 500,
                "the recorder's own output events all arrive {log}"
            );

            // The upstream bridge comes up: the next notification reaches it.
            let upstream = ah_command_trace_server::test_utils::TestServer::new(&upstream_socket);
            let received = upstream.clone();
            let upstream_task = tokio::spawn(async move { upstream.run().await });
            let later = ShellCommand::spawn("true");
            let deadline = Instant::now() + Duration::from_secs(10);
            let relayed = loop {
                send(&socket, &[later.start(), later.end(0)]).await;
                let requests = received.get_requests().await;
                if !requests.is_empty() || Instant::now() >= deadline {
                    break requests;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            };
            bridge.shutdown().await;
            upstream_task.abort();
            assert!(
                relayed.iter().any(
                    |request| matches!(request, Request::CommandStart(start) if start.pid == later.pid())
                ),
                "a notification after the upstream appears is relayed: {relayed:#?} {log}"
            );
        }

        /// A healthy upstream bridge receives every notification, in the
        /// order the shim sent it.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        #[serial_test::parallel(env)]
        async fn test_relay_delivers_every_notification_in_order() {
            let log = TestLog::new("test_relay_delivers_every_notification_in_order");
            let sockets = socket_dir();
            let upstream_socket = sockets.path().join("u.sock");
            let upstream = ah_command_trace_server::test_utils::TestServer::new(&upstream_socket);
            let received = upstream.clone();
            let upstream_task = tokio::spawn(async move { upstream.run().await });
            let socket = sockets.path().join("b.sock");
            let (event_tx, _) = broadcast::channel(16);
            let bridge = CommandTraceBridge::start(
                CommandTraceBridgeConfig::new(&socket).with_upstream(&upstream_socket),
                event_tx,
            )
            .await
            .expect("start the bridge");
            let command = ShellCommand::spawn("true");
            send(&socket, &numbered_output(&command, 0, 300, 64)).await;
            let deadline = Instant::now() + Duration::from_secs(20);
            let relayed = loop {
                let requests = received.get_requests().await;
                if requests.iter().any(|request| matches!(request, Request::CommandEnd(_)))
                    || Instant::now() >= deadline
                {
                    break requests;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            };
            bridge.shutdown().await;
            upstream_task.abort();
            assert_eq!(
                chunk_numbers(&relayed),
                (0..300).collect::<Vec<_>>(),
                "every chunk, in order {log}"
            );
            assert!(
                matches!(relayed.first(), Some(Request::CommandStart(_)))
                    && matches!(relayed.last(), Some(Request::CommandEnd(_))),
                "the start first and the end last {log}"
            );
        }

        /// An upstream bridge that accepts the relay's connection and never
        /// reads: the shim is never held, the recorder's own events all
        /// arrive, and what reaches upstream is an in-order prefix of the
        /// queue's worth, the rest dropped rather than queued without bound.
        /// Mutation proof: a relay that waits for room in its queue (a
        /// blocking send in `UpstreamRelay::forward`) holds the shim and
        /// fails the bound in `shim_sends_within_bound`.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        #[serial_test::parallel(env)]
        async fn test_relay_to_a_stalled_upstream_never_holds_the_shim_and_drops_past_its_bound() {
            let log = TestLog::new(
                "test_relay_to_a_stalled_upstream_never_holds_the_shim_and_drops_past_its_bound",
            );
            let sockets = socket_dir();
            let upstream_socket = sockets.path().join("u.sock");
            let listener =
                std::os::unix::net::UnixListener::bind(&upstream_socket).expect("bind upstream");
            listener.set_nonblocking(true).expect("nonblocking listener");
            // Accept every connection the relay makes and hold each without
            // reading: the upstream stays reachable and stays stalled, so a
            // relay that waited for it would wait on every connection.
            let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let held = {
                let stop = std::sync::Arc::clone(&stop);
                std::thread::spawn(move || {
                    let mut streams = Vec::new();
                    while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                        match listener.accept() {
                            Ok((stream, _)) => streams.push(stream),
                            Err(_) => std::thread::sleep(Duration::from_millis(10)),
                        }
                    }
                    streams
                })
            };
            let socket = sockets.path().join("b.sock");
            let (event_tx, mut events) = {
                let (tx, _) = broadcast::channel(8192);
                let rx = tx.subscribe();
                (tx, rx)
            };
            let bridge = CommandTraceBridge::start(
                CommandTraceBridgeConfig::new(&socket).with_upstream(&upstream_socket),
                event_tx,
            )
            .await
            .expect("start the bridge");
            // 4000 chunks of 4 KiB: more than the socket buffers and the
            // relay's 1024-notification queue hold together.
            const CHUNKS: usize = 4000;
            let command = ShellCommand::spawn("true");
            let frames = numbered_output(&command, 0, CHUNKS, 4096);
            let seen = shim_sends_within_bound(&socket, &frames, &mut events, &log).await;
            assert_eq!(
                seen, CHUNKS,
                "the recorder's own output events all arrive {log}"
            );

            // Now read what the relay managed to send on its first
            // connection, until it goes quiet.
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
            let mut streams = held.join().expect("the accepting thread");
            assert!(
                !streams.is_empty(),
                "the relay connected to the upstream bridge {log}"
            );
            let mut stream = streams.swap_remove(0);
            stream.set_nonblocking(false).expect("blocking reads");
            stream.set_read_timeout(Some(Duration::from_secs(2))).expect("read timeout");
            let mut bytes = Vec::new();
            let mut buffer = vec![0u8; 1 << 16];
            loop {
                match std::io::Read::read(&mut stream, &mut buffer) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => bytes.extend_from_slice(&buffer[..n]),
                }
            }
            bridge.shutdown().await;
            let mut relayed = Vec::new();
            let mut at = 0;
            while at + 4 <= bytes.len() {
                let length =
                    u32::from_le_bytes(bytes[at..at + 4].try_into().expect("length")) as usize;
                if at + 4 + length > bytes.len() {
                    break;
                }
                relayed.push(
                    ah_command_trace_proto::decode_ssz::<Request>(&bytes[at + 4..at + 4 + length])
                        .expect("a relayed frame decodes"),
                );
                at += 4 + length;
            }
            let numbers = chunk_numbers(&relayed);
            assert!(
                !numbers.is_empty() && numbers.len() < CHUNKS,
                "a prefix reaches the stalled upstream and the rest is dropped \
                 ({} of {CHUNKS} relayed) {log}",
                numbers.len()
            );
            assert!(
                numbers.windows(2).all(|pair| pair[0] < pair[1]) && numbers[0] == 0,
                "what reaches upstream is in order, from the first chunk {log}"
            );
        }

        /// An upstream bridge that stops reading, then resumes: the relay's
        /// write times out ([`UPSTREAM_IO_DEADLINE`]), drops the stalled
        /// connection and what it could not deliver, and the next
        /// notification connects again; what follows arrives, in order,
        /// over the new connection. The shim is never held.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        #[serial_test::parallel(env)]
        async fn test_relay_drops_a_stalled_connection_at_its_deadline_and_reconnects() {
            let log = TestLog::new(
                "test_relay_drops_a_stalled_connection_at_its_deadline_and_reconnects",
            );
            let sockets = socket_dir();
            let upstream_socket = sockets.path().join("u.sock");
            let listener =
                std::os::unix::net::UnixListener::bind(&upstream_socket).expect("bind upstream");
            // The first connection is held unread (the stall); the next one
            // is read to its end (the bridge resumed).
            let upstream = std::thread::spawn(move || -> std::io::Result<Vec<u8>> {
                let (_stalled, _) = listener.accept()?;
                let (mut resumed, _) = listener.accept()?;
                resumed.set_read_timeout(Some(Duration::from_secs(60)))?;
                let mut bytes = Vec::new();
                std::io::Read::read_to_end(&mut resumed, &mut bytes)?;
                Ok(bytes)
            });
            let socket = sockets.path().join("b.sock");
            let (event_tx, mut events) = {
                let (tx, _) = broadcast::channel(8192);
                let rx = tx.subscribe();
                (tx, rx)
            };
            let bridge = CommandTraceBridge::start(
                CommandTraceBridgeConfig::new(&socket).with_upstream(&upstream_socket),
                event_tx,
            )
            .await
            .expect("start the bridge");

            // During the stall: more than the connection and the queue hold.
            let stalled = ShellCommand::spawn("true");
            let during = numbered_output(&stalled, 0, 3000, 4096);
            let seen = shim_sends_within_bound(&socket, &during, &mut events, &log).await;
            assert_eq!(
                seen, 3000,
                "the recorder's own output events all arrive {log}"
            );
            // Past the deadline, the stalled connection is gone.
            tokio::time::sleep(UPSTREAM_IO_DEADLINE + Duration::from_secs(2)).await;

            // After it: every notification reaches the resumed bridge.
            const AFTER: usize = 100_000;
            let resumed = ShellCommand::spawn("true");
            let after = numbered_output(&resumed, AFTER, 200, 64);
            let seen = shim_sends_within_bound(&socket, &after, &mut events, &log).await;
            assert_eq!(seen, 200, "{log}");
            tokio::time::sleep(Duration::from_millis(500)).await;
            bridge.shutdown().await;
            let bytes = tokio::task::spawn_blocking(move || upstream.join())
                .await
                .expect("join")
                .expect("the upstream thread")
                .expect("the relay reconnected to the resumed bridge");
            let mut relayed = Vec::new();
            let mut at = 0;
            while at + 4 <= bytes.len() {
                let length =
                    u32::from_le_bytes(bytes[at..at + 4].try_into().expect("length")) as usize;
                if at + 4 + length > bytes.len() {
                    break;
                }
                relayed.push(
                    ah_command_trace_proto::decode_ssz::<Request>(&bytes[at + 4..at + 4 + length])
                        .expect("a relayed frame decodes"),
                );
                at += 4 + length;
            }
            let numbers = chunk_numbers(&relayed);
            assert!(
                numbers.windows(2).all(|pair| pair[0] < pair[1]),
                "the new connection carries its notifications in order {log}"
            );
            let after_numbers: Vec<usize> =
                numbers.iter().copied().filter(|number| *number >= AFTER).collect();
            assert_eq!(
                after_numbers,
                (AFTER..AFTER + 200).collect::<Vec<_>>(),
                "every notification after the stall reaches the resumed bridge {log}"
            );
            assert!(
                numbers.iter().filter(|number| **number < AFTER).count() < 3000,
                "what the stall held up is partly dropped, not all delivered late {log}"
            );
        }

        /// `[anti_halting] enabled = false` disables the monitor cleanly:
        /// the bridge still traces (its session events still flow), but runs
        /// no monitor, so a stalling command is never diagnosed, concluded,
        /// persisted or published.
        ///
        /// @tag anti-halting
        /// @tag integration
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        #[serial_test::parallel(env)]
        async fn test_live_monitor_disabled_by_configuration() {
            let mut log = TestLog::new("test_live_monitor_disabled_by_configuration");
            let database = SessionDatabase::new("ses_disabled").await;
            let evidence = tempfile::tempdir().expect("evidence dir");
            let sockets = socket_dir();
            let socket = sockets.path().join("b.sock");
            let (event_tx, mut traced) = {
                let (tx, _) = broadcast::channel(256);
                let rx = tx.subscribe();
                (tx, rx)
            };
            let setup = LiveAntiHaltingSetup::new(
                fast_config(evidence.path()).with_enabled(false),
                "ses_disabled",
            )
            .with_channel(database.channel());
            let bridge = CommandTraceBridge::start(
                CommandTraceBridgeConfig::new(&socket).with_anti_halting(setup),
                event_tx,
            )
            .await
            .expect("start the bridge");
            assert!(bridge.anti_halting().is_none(), "no monitor runs: {log}");

            let stuck = ShellCommand::spawn("sleep 600; :");
            send(&socket, &[stuck.start()]).await;
            let traced_start = tokio::time::timeout(Duration::from_secs(5), traced.recv()).await;
            log.line(format!("traced: {traced_start:?}"));
            assert!(
                matches!(traced_start, Ok(Ok(SessionEvent::CommandStart { .. }))),
                "the bridge still traces: {log}"
            );
            // Well past the deadline and a whole diagnosis budget.
            tokio::time::sleep(Duration::from_secs(4)).await;
            let events = database.events().await;
            log.line(format!("queue: {events:#?}"));
            assert!(events.is_empty(), "nothing is published: {log}");
            assert!(
                bundles(evidence.path()).is_empty(),
                "nothing is diagnosed: {log}"
            );
            bridge.shutdown().await;
        }

        /// A traced process that outlives the session (a daemon the
        /// agent left running, a command the monitor took over) keeps its
        /// connection, and with it the handler that feeds the agent-commands
        /// task: the bridge's shutdown should still be prompt.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        #[serial_test::parallel(env)]
        async fn bridge_shutdown_is_prompt_with_a_lingering_connection() {
            async fn shutdown_time(with_commands: bool) -> Duration {
                let sockets = socket_dir();
                let socket = sockets.path().join("b.sock");
                let (event_tx, _) = broadcast::channel(16);
                let (commands, _commands_rx) = broadcast::channel(16);
                let mut config = CommandTraceBridgeConfig::new(&socket);
                if with_commands {
                    config = config.with_agent_commands(
                        crate::command_trace_bridge::AgentCommandsSetup {
                            agent_host_pid: std::process::id(),
                            session_id: "ses_linger".into(),
                            events: commands,
                        },
                    );
                }
                let bridge =
                    CommandTraceBridge::start(config, event_tx).await.expect("start the bridge");
                let deadline = Instant::now() + Duration::from_secs(10);
                let _lingering = loop {
                    match ah_ipc::connect(&socket).await {
                        Ok(stream) => break stream,
                        Err(_) if Instant::now() < deadline => {
                            tokio::time::sleep(Duration::from_millis(20)).await;
                        }
                        Err(error) => panic!("connect: {error}"),
                    }
                };
                tokio::time::sleep(Duration::from_millis(300)).await;
                let started = Instant::now();
                bridge.shutdown().await;
                started.elapsed()
            }
            let without = shutdown_time(false).await;
            let with = shutdown_time(true).await;
            assert!(
                with < Duration::from_secs(2),
                "shutdown took {with:?} with the agent-commands feed, {without:?} without"
            );
        }
    }
}
