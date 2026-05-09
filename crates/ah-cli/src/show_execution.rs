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

use ah_core::task_manager_ipc::connect as ipc_connect;
use ah_passthrough_protocol::{FollowerToServer, ServerToFollower};
use anyhow::{Context, Result};
use clap::Parser;
use std::path::PathBuf;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::signal;
use tracing::debug;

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

        if self.remote_via_daemon {
            let session = self
                .session
                .as_deref()
                .context("--remote-via-daemon requires --session")?;
            let execution = self
                .id
                .as_deref()
                .context("--remote-via-daemon requires --id")?;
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
            return run_follower(stream, stdio).await;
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

        run_follower(stream, stdio).await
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
    let (mut reader, mut writer) = tokio::io::split(stream);
    let FollowerStdio {
        stdin: mut local_stdin,
        stdout: mut local_stdout,
    } = stdio;

    // Reader task: decode server-to-follower frames and bridge output to
    // the local stdout.
    let mut reader_task = tokio::spawn(async move {
        loop {
            match ServerToFollower::read_from(&mut reader).await {
                Ok(ServerToFollower::PtyData(data)) => {
                    let _ = local_stdout.write_all(&data).await;
                    let _ = local_stdout.flush().await;
                }
                Ok(ServerToFollower::Resize { cols, rows }) => {
                    debug!(cols, rows, "session socket resize");
                }
                Ok(ServerToFollower::CommandChunk(chunk)) => {
                    let _ = local_stdout.write_all(&chunk.data).await;
                    let _ = local_stdout.flush().await;
                }
                Ok(ServerToFollower::ExitCode(code)) => {
                    debug!(exit_code = code, "Received PtyExit from recorder");
                    break;
                }
                Ok(ServerToFollower::ExitStatus(_)) => {
                    break;
                }
                Ok(ServerToFollower::Other(_)) => {
                    // Non-follower-channel frames (e.g. control-plane
                    // signals) are ignored; matches pre-refactor behavior.
                }
                Err(_) => break,
            }
        }
    });

    // Writer task: forward local stdin to the server as keystroke frames.
    let writer_task = tokio::spawn(async move {
        let mut buf = [0u8; 1024];
        loop {
            let n = match local_stdin.read(&mut buf).await {
                Ok(0) => return,
                Ok(n) => n,
                Err(_) => return,
            };
            let msg = FollowerToServer::Keystrokes(buf[..n].to_vec());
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
