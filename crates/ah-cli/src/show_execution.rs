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
use ah_passthrough_protocol::{FollowerToServer, ServerToFollower};
use anyhow::{Context, Result};
use clap::Parser;
use std::io::IsTerminal;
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
#[derive(Debug, Clone)]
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
}

impl Default for FollowerOptions {
    fn default() -> Self {
        Self {
            prediction_mode: PredictionMode::Auto,
            prediction_transport: PredictionTransport::Local,
            prediction_threshold: Duration::from_millis(15),
            prediction_rtt_timeout: Duration::from_millis(500),
            backlog_floor_tx: None,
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
        let _raw_mode = RawModeGuard::enable_if_terminal()?;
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
            let stream = ah_daemon::rpc::client::open_session_socket_tunnel_via_daemon(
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
    let reader_floor_tx = options.backlog_floor_tx.clone();
    let mut reader_task = tokio::spawn(async move {
        for frame in buffered_frames {
            if handle_server_frame(
                frame,
                &reader_echo,
                &reader_stdout,
                clock_origin,
                &reader_floor_tx,
            )
            .await
            {
                return;
            }
        }

        while let Ok(frame) = ServerToFollower::read_from(&mut reader).await {
            if handle_server_frame(
                frame,
                &reader_echo,
                &reader_stdout,
                clock_origin,
                &reader_floor_tx,
            )
            .await
            {
                break;
            }
        }
    });

    // Writer task: forward local stdin to the server as keystroke frames.
    let writer_stdout = local_stdout.clone();
    let writer_echo = predictive_echo.clone();
    let writer_task = tokio::spawn(async move {
        let mut buf = [0u8; 1024];
        let mut pending = Vec::new();
        loop {
            let n = match local_stdin.read(&mut buf).await {
                Ok(0) => return,
                Ok(n) => n,
                Err(_) => return,
            };
            pending.extend_from_slice(&buf[..n]);
            let input = drain_terminal_auto_responses(&mut pending);
            if input.is_empty() {
                continue;
            }
            let predicted_output = {
                let mut echo = writer_echo.lock().await;
                echo.handle_local_input(&input, clock_origin.elapsed())
            };
            write_stdout_bytes(&writer_stdout, &predicted_output).await;

            let msg = FollowerToServer::Keystrokes(input);
            if msg.write_to(&mut writer).await.is_err() {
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
    backlog_floor_tx: &Option<crossbeam_channel::Sender<u64>>,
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
            if let Some(tx) = backlog_floor_tx {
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
            true
        }
        ServerToFollower::ExitStatus(_) => true,
        ServerToFollower::Pong(_) | ServerToFollower::Other(_) => {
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

fn drain_terminal_auto_responses(buffer: &mut Vec<u8>) -> Vec<u8> {
    let mut output = Vec::with_capacity(buffer.len());
    let mut index = 0;

    while index < buffer.len() {
        if buffer[index] != 0x1b {
            output.push(buffer[index]);
            index += 1;
            continue;
        }

        let Some(kind) = buffer.get(index + 1).copied() else {
            break;
        };

        if kind == b'[' {
            let Some(end) = find_csi_end(buffer, index + 2) else {
                break;
            };
            let sequence = &buffer[index..=end];
            if is_terminal_report_csi(sequence) {
                index = end + 1;
            } else {
                output.extend_from_slice(sequence);
                index = end + 1;
            }
            continue;
        }

        if kind == b'^' && buffer.get(index + 2) == Some(&b'R') {
            // Ghostty can answer terminal queries with ESC ^ R before a DCS
            // terminal-name report. It is not a user key sequence and, unlike
            // PM/APC string controls, we have observed it without its own ST.
            index += 3;
            continue;
        }

        if matches!(kind, b'P' | b']' | b'^' | b'_') {
            let Some(end) = find_string_control_end(buffer, index + 2) else {
                break;
            };
            // DCS/OSC/PM/APC responses such as Ghostty's terminal-name report
            // are generated by the outer terminal, not typed by the user. Do not
            // inject them into the supervised agent's prompt.
            index = end;
            continue;
        }

        output.push(buffer[index]);
        index += 1;
    }

    buffer.drain(..index);
    output
}

fn find_csi_end(buffer: &[u8], start: usize) -> Option<usize> {
    buffer[start..]
        .iter()
        .position(|byte| (0x40..=0x7e).contains(byte))
        .map(|offset| start + offset)
}

fn find_string_control_end(buffer: &[u8], start: usize) -> Option<usize> {
    let mut index = start;
    while index < buffer.len() {
        if buffer[index] == 0x07 {
            return Some(index + 1);
        }
        if buffer[index] == 0x1b && buffer.get(index + 1) == Some(&b'\\') {
            return Some(index + 2);
        }
        index += 1;
    }
    None
}

fn is_terminal_report_csi(sequence: &[u8]) -> bool {
    if !sequence.starts_with(b"\x1b[") {
        return false;
    }
    let Some(final_byte) = sequence.last().copied() else {
        return false;
    };
    let body = &sequence[2..sequence.len().saturating_sub(1)];

    match final_byte {
        // Primary/secondary device attributes.
        b'c' => body.starts_with(b"?") || body.starts_with(b">"),
        // Kitty keyboard protocol status reports, for example ESC[?7u.
        b'u' => body.starts_with(b"?"),
        // Focus in/out reports emitted when focus tracking is enabled.
        b'I' | b'O' => body.is_empty(),
        // DECRPM mode reports, for example ESC[?2026;2$y.
        b'y' => body.contains(&b'$'),
        // Cursor position reports, for example ESC[12;40R. The recorder answers
        // cursor-position queries inside the supervised PTY, so outer-terminal
        // replies are auto-responses rather than user input.
        b'R' => is_cursor_position_report(sequence),
        // Device status reports, for example ESC[0n.
        b'n' => body.iter().all(|byte| byte.is_ascii_digit() || *byte == b';'),
        _ => false,
    }
}

fn is_cursor_position_report(sequence: &[u8]) -> bool {
    if !sequence.starts_with(b"\x1b[") || sequence.last() != Some(&b'R') {
        return false;
    }
    let body = &sequence[2..sequence.len().saturating_sub(1)];
    body.iter().all(|byte| byte.is_ascii_digit() || *byte == b';')
}

struct RawModeGuard {
    enabled: bool,
}

impl RawModeGuard {
    fn enable_if_terminal() -> Result<Self> {
        if std::io::stdin().is_terminal() {
            crossterm::terminal::enable_raw_mode()
                .context("failed to enable raw terminal mode for session follower")?;
            Ok(Self { enabled: true })
        } else {
            Ok(Self { enabled: false })
        }
    }
}

impl Drop for RawModeGuard {
    fn drop(&mut self) {
        if self.enabled {
            let _ = crossterm::terminal::disable_raw_mode();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::drain_terminal_auto_responses;

    #[test]
    fn terminal_response_filter_strips_ghostty_reports() {
        let mut buffer =
            b"/login\x1bP>|ghostty 1.3.1\x1b\\\x1b[?62;22;52c\x1b[?2026;2$y\r".to_vec();

        assert_eq!(drain_terminal_auto_responses(&mut buffer), b"/login\r");
        assert!(buffer.is_empty());
    }

    #[test]
    fn terminal_response_filter_strips_privacy_message_wrapped_report() {
        let mut buffer = b"\x1b^R\x1bP>|ghostty 1.3.1\x1b\\\x1b[?62;22;52c/login\r".to_vec();

        assert_eq!(drain_terminal_auto_responses(&mut buffer), b"/login\r");
        assert!(buffer.is_empty());
    }

    #[test]
    fn terminal_response_filter_does_not_block_input_after_privacy_report() {
        let mut buffer = b"\x1b^R/login\r".to_vec();

        assert_eq!(drain_terminal_auto_responses(&mut buffer), b"/login\r");
        assert!(buffer.is_empty());
    }

    #[test]
    fn terminal_response_filter_preserves_user_escape_keys() {
        let mut buffer = b"\x1b[A\x1b[Btyped\r".to_vec();

        assert_eq!(
            drain_terminal_auto_responses(&mut buffer),
            b"\x1b[A\x1b[Btyped\r"
        );
        assert!(buffer.is_empty());
    }

    #[test]
    fn terminal_response_filter_keeps_incomplete_report_pending() {
        let mut buffer = b"ok\x1bP>|ghostty".to_vec();

        assert_eq!(drain_terminal_auto_responses(&mut buffer), b"ok");
        assert_eq!(buffer, b"\x1bP>|ghostty");

        buffer.extend_from_slice(b" 1.3.1\x1b\\\r");
        assert_eq!(drain_terminal_auto_responses(&mut buffer), b"\r");
        assert!(buffer.is_empty());
    }

    #[test]
    fn terminal_response_filter_strips_cursor_and_status_reports() {
        let mut buffer = b"\x1b[12;40Rhello\x1b[0n".to_vec();

        assert_eq!(drain_terminal_auto_responses(&mut buffer), b"hello");
        assert!(buffer.is_empty());
    }
}
