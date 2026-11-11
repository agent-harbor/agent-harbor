// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah show-sandbox-execution` — attach to a running recorder's session
//! socket and bridge it to local stdio.
//!
//! # M13e1 protocol/transport split
//!
//! The CLI subcommand is now a thin wrapper:
//!
//! - [`ShowExecArgs::run`] resolves the UDS path, opens it, and hands the
//!   connected stream to [`run_follower`].
//! - [`run_follower`] drives the typed
//!   [`ah_passthrough_protocol::ServerToFollower`] /
//!   [`ah_passthrough_protocol::FollowerToServer`] protocol against any
//!   `AsyncRead + AsyncWrite + Unpin + Send + 'static` stream — it is
//!   transport-agnostic so M13e2's QUIC-tunneled stream can plug in with
//!   no client-side branching.
//!
//! The selection between UDS and tunneled transport happens entirely above
//! [`run_follower`]; the protocol code never knows the difference.

use crate::predictive_echo::{PredictiveEcho, PredictiveEchoConfig, prediction_enabled_for};
use ah_core::task_manager_ipc::connect as ipc_connect;
use ah_core::task_manager_wire::{
    RunnerReplacingAbortedPayload, RunnerReplacingPayload, TaskManagerMessage,
};
use ah_passthrough_protocol::{FollowerToServer, ServerToFollower};
use anyhow::{Context, Result};
use clap::Parser;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant as StdInstant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::signal;
use tokio::sync::Mutex;
use tokio::time::{Instant as TokioInstant, timeout};
use tracing::debug;

pub use crate::predictive_echo::{PredictionMode, PredictionTransport};

static NEXT_PASSTHROUGH_PING_ID: AtomicU64 = AtomicU64::new(1);

/// Attach to a running recorder session socket and stream output.
#[derive(Parser, Debug, Clone)]
pub struct ShowExecArgs {
    /// Original command (for display only)
    #[arg(value_name = "CMD")]
    pub command: String,

    /// Legacy no-op flag kept for compatibility with older helper strings
    #[arg(long, default_value_t = false, hide = true)]
    pub follow: bool,

    /// Execution id (telemetry only, except in `--remote-via-daemon` mode
    /// where it identifies the execution to tunnel to).
    #[arg(long, value_name = "ID")]
    pub id: Option<String>,

    /// Session id (telemetry only, except in `--remote-via-daemon` mode
    /// where it identifies the session whose recorder owns the
    /// session-socket the daemon should tunnel to).
    #[arg(long, value_name = "SESSION")]
    pub session: Option<String>,

    /// Path to the session socket (Unix domain). Ignored when
    /// `--remote-via-daemon` is set.
    #[arg(long, value_name = "PATH")]
    pub session_socket: Option<PathBuf>,

    /// M13e2 (N6c): instead of opening the session-socket UDS directly,
    /// open a tunnel through the local `ah daemon`'s control socket. The
    /// daemon resolves the session-socket path (or, in remote mode,
    /// CONNECTs to the executor's daemon — stubbed today) and bridges
    /// bytes between this follower and the recorder. Requires `--id` and
    /// `--session` to identify the target.
    #[arg(long, default_value_t = false)]
    pub remote_via_daemon: bool,

    /// Path to the daemon control socket. Used only when
    /// `--remote-via-daemon` is set; defaults to `AH_DAEMON_SOCKET` env var
    /// or the standard daemon discovery path.
    #[arg(long, value_name = "PATH")]
    pub daemon_socket: Option<PathBuf>,

    /// Predict local printable keystrokes before the recorder echoes them.
    ///
    /// `auto` enables prediction only for daemon-mediated tunnels whose
    /// measured session-socket RTT is at or above `--predict-threshold-ms`.
    /// Local direct-UDS followers stay unpredicted in `auto`.
    #[arg(long, value_enum, default_value_t = PredictionMode::Auto)]
    pub predict: PredictionMode,

    /// RTT threshold for `--predict=auto`.
    #[arg(long, default_value_t = 15)]
    pub predict_threshold_ms: u64,
}

/// Local stdio handles forwarded by [`run_follower`] to and from the
/// connected protocol stream.
///
/// Splitting these out (rather than reading `tokio::io::stdin()` /
/// `stdout()` inside `run_follower`) keeps the function fully testable: the
/// in-memory transport tests in `ah-passthrough-protocol` and elsewhere
/// pass `tokio::io::duplex` halves here so they can drive both ends without
/// touching the process stdio.
pub struct FollowerStdio<I, O>
where
    I: AsyncRead + Unpin + Send + 'static,
    O: AsyncWrite + Unpin + Send + 'static,
{
    /// Local input — bytes read here are forwarded as
    /// [`FollowerToServer::Keystrokes`].
    pub stdin: I,
    /// Local output — bytes received as
    /// [`ServerToFollower::PtyData`] / [`ServerToFollower::CommandChunk`]
    /// are written here.
    pub stdout: O,
}

/// Runtime options for the transport-agnostic follower driver.
///
/// Not `Clone`: `control_rx` is a receiver, and a second copy of it would
/// silently split the control frames between two writers.
#[derive(Debug)]
pub struct FollowerOptions {
    /// Local echo prediction mode.
    pub prediction_mode: PredictionMode,
    /// Transport class used by `PredictionMode::Auto`.
    pub prediction_transport: PredictionTransport,
    /// Minimum measured RTT that enables predictions in auto mode.
    pub prediction_threshold: Duration,
    /// Maximum time spent waiting for the initial ping/pong RTT probe.
    pub prediction_rtt_timeout: Duration,
    /// Session-Sharing M14: sink for the recorder's advertised backlog floor
    /// (the recording-byte offset of the earliest byte in the replayed backlog).
    /// When set, the reader forwards the value of the first
    /// [`ServerToFollower::BacklogFloor`] frame here so the viewer can set its
    /// pre-backlog seek floor (`earliest_buffered_byte`). `None` for consumers
    /// that don't scrub (e.g. `ah show-sandbox-execution`).
    pub backlog_floor_tx: Option<crossbeam_channel::Sender<u64>>,
    /// Live-Upgrades LU-M3: sink for the recorded command's exit status, when
    /// the session ends. The reader forwards the first [`ServerToFollower::ExitCode`]
    /// or [`ServerToFollower::ExitStatus`] here, so a viewer can exit with the
    /// agent's status. `None` for consumers that only display output.
    pub exit_status_tx: Option<crossbeam_channel::Sender<u32>>,
    /// Fleet-Connect M11: out-of-band frames the CLIENT needs to send that are
    /// not keystrokes — in practice `Resize`, when the user's window changes.
    ///
    /// This is a channel into the writer task rather than a second handle on
    /// the stream because the writer owns the write half. Two writers on one
    /// stream would eventually interleave halfway through a length-prefixed
    /// frame and desynchronize the session for good; routing every frame
    /// through the one task makes that unrepresentable.
    pub control_rx: Option<tokio::sync::mpsc::UnboundedReceiver<FollowerToServer>>,
    /// Where the agent's terminal size is reported, from each
    /// [`ServerToFollower::Resize`] (a snapshot starts with one), in order with
    /// the output written to stdout: the report is made after the output that
    /// precedes it was written, and before the output after it. `None` for
    /// consumers that draw into a terminal whose size is not theirs to set.
    pub resize_sink: Option<ResizeSink>,
    /// Live-Upgrades LU-M3: ask the recorder for a screen snapshot of the session
    /// instead of its retained frames. The request is the first frame written,
    /// before any other: the recorder sends the retained frames at connect and
    /// repaints this follower from its terminal model when the request arrives,
    /// so the earlier it arrives the less of the retained frames is drawn.
    pub request_screen_backlog: bool,
    /// Live-Upgrades LU-M6: sink for what the stream says about the runner that
    /// serves it (a first frame, `RunnerReplacing`, and its abort), called from
    /// the reader, in order with the output written to stdout. `None` for
    /// consumers that do not follow a runner across an agent upgrade.
    pub runner_events: Option<RunnerEventSink>,
}

/// What a session stream tells its follower about the runner behind it
/// (`specs/Live-Upgrades.md` § Stop and resume).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunnerEvent {
    /// The connection delivered its first frame: a runner serves it. Sent once
    /// per connection, before that frame is handled.
    Live,
    /// The runner is about to replace the agent and, later, release the session
    /// socket (step 2, the fence).
    Replacing(RunnerReplacingPayload),
    /// The transition aborted after the fence: the runner stays.
    ReplacingAborted(RunnerReplacingAbortedPayload),
}

/// A callback taking the [`RunnerEvent`]s of a stream
/// ([`FollowerOptions::runner_events`]).
#[derive(Clone)]
pub struct RunnerEventSink(Arc<dyn Fn(RunnerEvent) + Send + Sync>);

impl RunnerEventSink {
    pub fn new(report: impl Fn(RunnerEvent) + Send + Sync + 'static) -> Self {
        Self(Arc::new(report))
    }

    /// Report `event` to the callback.
    pub fn emit(&self, event: RunnerEvent) {
        (self.0)(event);
    }
}

impl std::fmt::Debug for RunnerEventSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RunnerEventSink")
    }
}

/// The sinks the reader task forwards frames to.
struct ReaderSinks {
    backlog_floor_tx: Option<crossbeam_channel::Sender<u64>>,
    exit_status_tx: Option<crossbeam_channel::Sender<u32>>,
    resize_sink: Option<ResizeSink>,
    runner_events: Option<RunnerEventSink>,
}

/// A callback taking the agent's terminal size `(cols, rows)`
/// ([`FollowerOptions::resize_sink`]).
#[derive(Clone)]
pub struct ResizeSink(Arc<dyn Fn(u16, u16) + Send + Sync>);

impl ResizeSink {
    pub fn new(report: impl Fn(u16, u16) + Send + Sync + 'static) -> Self {
        Self(Arc::new(report))
    }
}

impl std::fmt::Debug for ResizeSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ResizeSink")
    }
}

impl Default for FollowerOptions {
    fn default() -> Self {
        Self {
            prediction_mode: PredictionMode::Auto,
            prediction_transport: PredictionTransport::Local,
            prediction_threshold: Duration::from_millis(15),
            prediction_rtt_timeout: Duration::from_millis(500),
            backlog_floor_tx: None,
            exit_status_tx: None,
            control_rx: None,
            resize_sink: None,
            request_screen_backlog: false,
            runner_events: None,
        }
    }
}

impl ShowExecArgs {
    /// Resolve the session-socket UDS path, connect, and run the
    /// transport-agnostic [`run_follower`] driver against it. Most of the
    /// actual protocol work lives there; this method only handles
    /// argument/env resolution and the UDS dial.
    ///
    /// When `--remote-via-daemon` is set, the UDS dial is replaced with a
    /// daemon tunnel handshake (M13e2 N6c) — the resulting stream is still
    /// `AsyncRead + AsyncWrite + Unpin + Send + 'static` so [`run_follower`]
    /// runs unchanged.
    pub async fn run(self) -> Result<()> {
        let stdio = FollowerStdio {
            stdin: tokio::io::stdin(),
            stdout: tokio::io::stdout(),
        };
        let prediction_mode = self.predict;
        let prediction_threshold = Duration::from_millis(self.predict_threshold_ms);

        if self.remote_via_daemon {
            let session =
                self.session.as_deref().context("--remote-via-daemon requires --session")?;
            let execution = self.id.as_deref().context("--remote-via-daemon requires --id")?;
            let daemon_sock = if let Some(p) = self.daemon_socket {
                p
            } else if let Ok(env) = std::env::var("AH_DAEMON_SOCKET") {
                PathBuf::from(env)
            } else {
                anyhow::bail!(
                    "--remote-via-daemon: daemon socket path not provided and AH_DAEMON_SOCKET missing"
                );
            };
            let stream = ah_server::rpc::client::open_session_socket_tunnel_via_daemon(
                &daemon_sock,
                session,
                execution,
            )
            .await
            .map_err(|e| anyhow::anyhow!("opening session-socket tunnel via daemon: {e}"))?;
            return run_follower_with_options(
                stream,
                stdio,
                FollowerOptions {
                    prediction_mode,
                    prediction_transport: PredictionTransport::RemoteViaDaemon,
                    prediction_threshold,
                    ..FollowerOptions::default()
                },
            )
            .await;
        }

        let socket_path = if let Some(p) = self.session_socket {
            p
        } else {
            let env = std::env::var("AH_CMDTRACE_SESSION_SOCKET")
                .context("session socket not provided and AH_CMDTRACE_SESSION_SOCKET missing")?;
            PathBuf::from(env)
        };

        let stream = ipc_connect(&socket_path)
            .await
            .with_context(|| format!("Failed to connect to {}", socket_path.display()))?;

        run_follower_with_options(
            stream,
            stdio,
            FollowerOptions {
                prediction_mode,
                prediction_transport: PredictionTransport::Local,
                prediction_threshold,
                ..FollowerOptions::default()
            },
        )
        .await
    }
}

/// Drive the typed session-socket protocol over an arbitrary connected
/// stream.
///
/// This is the **client side** of the M13e1 protocol/transport split.
/// `stream` may be a Unix domain socket (current production use), a
/// `tokio::io::duplex` half (in-memory tests), or — under M13e2 — a
/// QUIC-tunneled bidirectional stream. The function does not care which.
///
/// Behavior matches the pre-refactor `ShowExecArgs::run` byte-for-byte:
///
/// - Spawns a reader task that decodes [`ServerToFollower`] frames and
///   bridges output frames (`PtyData`, `CommandChunk`) onto `stdio.stdout`,
///   logs `Resize` at debug level, and exits the loop on `ExitCode` /
///   `ExitStatus`.
/// - Spawns a writer task that reads from `stdio.stdin` in 1 KiB chunks and
///   forwards each chunk as [`FollowerToServer::Keystrokes`].
/// - Waits for the reader to terminate (EOF / exit frame) or SIGINT, then
///   aborts the writer.
pub async fn run_follower<S, I, O>(stream: S, stdio: FollowerStdio<I, O>) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    I: AsyncRead + Unpin + Send + 'static,
    O: AsyncWrite + Unpin + Send + 'static,
{
    run_follower_with_options(stream, stdio, FollowerOptions::default()).await
}

/// Drive the typed session-socket protocol with explicit follower options.
///
/// The default [`run_follower`] path preserves local direct-UDS behavior:
/// `PredictionMode::Auto` is treated as disabled unless the caller marks the
/// transport as [`PredictionTransport::RemoteViaDaemon`] and the initial
/// ping/pong RTT probe exceeds the configured threshold.
pub async fn run_follower_with_options<S, I, O>(
    mut stream: S,
    stdio: FollowerStdio<I, O>,
    options: FollowerOptions,
) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    I: AsyncRead + Unpin + Send + 'static,
    O: AsyncWrite + Unpin + Send + 'static,
{
    // The screen request goes first, before the latency probe and before any
    // input, so the recorder swaps this follower onto its screen snapshot as
    // early as it can (`specs/Live-Upgrades-M3-Snapshot-Attach-Design.md`).
    if options.request_screen_backlog {
        FollowerToServer::RequestScreenBacklog
            .write_to(&mut stream)
            .await
            .context("failed to ask the recorder for the screen snapshot")?;
    }
    let (measured_rtt, buffered_frames) = if options.prediction_mode == PredictionMode::Auto
        && options.prediction_transport == PredictionTransport::RemoteViaDaemon
    {
        measure_prediction_rtt(&mut stream, options.prediction_rtt_timeout).await
    } else {
        (None, Vec::new())
    };
    let prediction_enabled = prediction_enabled_for(
        options.prediction_mode,
        options.prediction_transport,
        measured_rtt,
        options.prediction_threshold,
    );
    debug!(
        mode = ?options.prediction_mode,
        transport = ?options.prediction_transport,
        threshold_ms = options.prediction_threshold.as_millis(),
        measured_rtt_ms = measured_rtt.map(|rtt| rtt.as_millis()),
        enabled = prediction_enabled,
        "predictive local echo gate resolved"
    );

    let (mut reader, mut writer) = tokio::io::split(stream);
    let FollowerStdio {
        stdin: mut local_stdin,
        stdout: local_stdout,
    } = stdio;
    let local_stdout = Arc::new(Mutex::new(local_stdout));
    let predictive_echo = Arc::new(Mutex::new(PredictiveEcho::new(
        prediction_enabled,
        PredictiveEchoConfig::default(),
    )));
    let clock_origin = StdInstant::now();

    // Reader task: decode server-to-follower frames and bridge output to
    // the local stdout.
    let reader_stdout = local_stdout.clone();
    let reader_echo = predictive_echo.clone();
    let sinks = ReaderSinks {
        backlog_floor_tx: options.backlog_floor_tx.clone(),
        exit_status_tx: options.exit_status_tx.clone(),
        resize_sink: options.resize_sink.clone(),
        runner_events: options.runner_events.clone(),
    };
    let mut reader_task = tokio::spawn(async move {
        // The first frame of the connection, whatever it is, shows that a
        // runner serves it; the viewer of an upgrade learns of the new runner
        // from it.
        let mut announced_live = false;
        let mut announce_live = |sinks: &ReaderSinks| {
            if !std::mem::replace(&mut announced_live, true) {
                if let Some(events) = &sinks.runner_events {
                    (events.0)(RunnerEvent::Live);
                }
            }
        };
        for frame in buffered_frames {
            announce_live(&sinks);
            if handle_server_frame(frame, &reader_echo, &reader_stdout, clock_origin, &sinks).await
            {
                return;
            }
        }

        while let Ok(frame) = ServerToFollower::read_from(&mut reader).await {
            announce_live(&sinks);
            if handle_server_frame(frame, &reader_echo, &reader_stdout, clock_origin, &sinks).await
            {
                break;
            }
        }
    });

    // Writer task: forward local stdin to the server as keystroke frames.
    let writer_stdout = local_stdout.clone();
    let writer_echo = predictive_echo.clone();
    let mut control_rx = options.control_rx;
    let writer_task = tokio::spawn(async move {
        let mut buf = [0u8; 1024];
        loop {
            // A control frame and a keystroke are both just frames to write;
            // the only rule is that one task writes them, one at a time.
            let outbound = tokio::select! {
                read = local_stdin.read(&mut buf) => {
                    let n = match read {
                        Ok(0) => return,
                        Ok(n) => n,
                        Err(_) => return,
                    };
                    let predicted_output = {
                        let mut echo = writer_echo.lock().await;
                        echo.handle_local_input(&buf[..n], clock_origin.elapsed())
                    };
                    write_stdout_bytes(&writer_stdout, &predicted_output).await;
                    FollowerToServer::Keystrokes(buf[..n].to_vec())
                }
                control = async {
                    match control_rx.as_mut() {
                        Some(rx) => rx.recv().await,
                        // No control channel: park forever so the select
                        // resolves on stdin alone, rather than spinning on a
                        // branch that is immediately ready with `None`.
                        None => std::future::pending().await,
                    }
                } => {
                    match control {
                        Some(frame) => frame,
                        // The sender was dropped — the client stopped tracking
                        // its window. Keystrokes must keep flowing.
                        None => {
                            control_rx = None;
                            continue;
                        }
                    }
                }
            };

            if outbound.write_to(&mut writer).await.is_err() {
                break;
            }
        }
    });

    // Exit when the server closes the stream or on SIGINT/SIGTERM.
    tokio::select! {
        _ = signal::ctrl_c() => {},
        _ = &mut reader_task => {},
    }

    writer_task.abort();
    reader_task.abort();
    Ok(())
}

async fn measure_prediction_rtt<S>(
    stream: &mut S,
    rtt_timeout: Duration,
) -> (Option<Duration>, Vec<ServerToFollower>)
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let ping_id = NEXT_PASSTHROUGH_PING_ID.fetch_add(1, Ordering::Relaxed);
    let started = TokioInstant::now();
    let mut buffered_frames = Vec::new();

    if FollowerToServer::Ping(ping_id).write_to(stream).await.is_err()
        || stream.flush().await.is_err()
    {
        return (None, buffered_frames);
    }

    loop {
        let Some(remaining) = rtt_timeout.checked_sub(started.elapsed()) else {
            return (None, buffered_frames);
        };

        match timeout(remaining, ServerToFollower::read_from(stream)).await {
            Ok(Ok(ServerToFollower::Pong(id))) if id == ping_id => {
                return (Some(started.elapsed()), buffered_frames);
            }
            Ok(Ok(ServerToFollower::Pong(_))) => {}
            Ok(Ok(frame)) => buffered_frames.push(frame),
            Ok(Err(_)) | Err(_) => return (None, buffered_frames),
        }
    }
}

async fn handle_server_frame<O>(
    frame: ServerToFollower,
    predictive_echo: &Arc<Mutex<PredictiveEcho>>,
    stdout: &Arc<Mutex<O>>,
    clock_origin: StdInstant,
    sinks: &ReaderSinks,
) -> bool
where
    O: AsyncWrite + Unpin + Send + 'static,
{
    match frame {
        ServerToFollower::BacklogFloor {
            recording_byte_offset,
        } => {
            // Session-Sharing M14: forward the recorder-advertised backlog floor
            // to the viewer (if it scrubs). Not terminal, produces no PTY output.
            if let Some(tx) = &sinks.backlog_floor_tx {
                let _ = tx.send(recording_byte_offset);
            }
            false
        }
        ServerToFollower::PtyData(data) => {
            let output = {
                let mut echo = predictive_echo.lock().await;
                echo.reconcile_server_bytes(&data, clock_origin.elapsed())
            };
            write_stdout_bytes(stdout, &output).await;
            false
        }
        ServerToFollower::Resize { cols, rows } => {
            debug!(cols, rows, "session socket resize");
            if let Some(sink) = &sinks.resize_sink {
                (sink.0)(cols, rows);
            }
            false
        }
        ServerToFollower::CommandChunk(chunk) => {
            let output = {
                let mut echo = predictive_echo.lock().await;
                echo.reconcile_server_bytes(&chunk.data, clock_origin.elapsed())
            };
            write_stdout_bytes(stdout, &output).await;
            false
        }
        ServerToFollower::ExitCode(code) => {
            debug!(exit_code = code, "Received PtyExit from recorder");
            if let Some(tx) = &sinks.exit_status_tx {
                let _ = tx.send(code);
            }
            true
        }
        ServerToFollower::ExitStatus(status) => {
            if let Some(tx) = &sinks.exit_status_tx {
                let _ = tx.send(status);
            }
            true
        }
        // The runner's fence and its abort (Live-Upgrades "Stop and resume"):
        // the viewer decides what they mean for what it shows and sends.
        ServerToFollower::Other(message) => {
            let event = match *message {
                TaskManagerMessage::RunnerReplacing(payload) => {
                    Some(RunnerEvent::Replacing(payload))
                }
                TaskManagerMessage::RunnerReplacingAborted(payload) => {
                    Some(RunnerEvent::ReplacingAborted(payload))
                }
                _ => None,
            };
            if let (Some(events), Some(event)) = (&sinks.runner_events, event) {
                (events.0)(event);
            }
            false
        }
        ServerToFollower::Pong(_) => {
            // Non-output frames are ignored after the startup RTT probe.
            false
        }
    }
}

async fn write_stdout_bytes<O>(stdout: &Arc<Mutex<O>>, bytes: &[u8])
where
    O: AsyncWrite + Unpin + Send + 'static,
{
    if bytes.is_empty() {
        return;
    }

    let mut stdout = stdout.lock().await;
    let _ = stdout.write_all(bytes).await;
    let _ = stdout.flush().await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// A viewer that asks for the screen writes that request before anything
    /// else, so the recorder repaints it from its model as early as it can.
    #[tokio::test]
    async fn viewer_asks_for_the_screen_before_anything_else() {
        let (client, mut server) = tokio::io::duplex(4096);
        let options = FollowerOptions {
            request_screen_backlog: true,
            ..Default::default()
        };
        let stdio = FollowerStdio {
            stdin: tokio::io::empty(),
            stdout: tokio::io::sink(),
        };
        let run = tokio::spawn(run_follower_with_options(client, stdio, options));
        let first = tokio::time::timeout(
            Duration::from_secs(5),
            FollowerToServer::read_from(&mut server),
        )
        .await;
        run.abort();
        assert_eq!(
            first.expect("the viewer wrote a frame").expect("the frame decodes"),
            FollowerToServer::RequestScreenBacklog
        );
    }
}
