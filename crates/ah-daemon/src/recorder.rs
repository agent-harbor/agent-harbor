// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M7 daemon-mediated AHR aggregator.
//!
//! Foreground recorders (`ah agent record`, the TUI passthrough recorder,
//! and friends) connect to the daemon's `task_manager_sock`. The first
//! frame they send is `TaskManagerMessage::RegisterSession { session_id }`;
//! every subsequent frame is dispatched against that session id and
//! written to a per-session `events.ahr` file via the existing
//! [`AhrEventWriterRegistry`] from `ah-rest-server`.
//!
//! Why reuse `AhrEventWriterRegistry` rather than re-implementing it: the
//! REST server's session store has been writing AHR events through this
//! exact API for months and has Cross-process semantics (no shared lock
//! with the recorder), per-event flush, and the same on-disk layout the
//! REST `/sessions/{id}/events` endpoint reads back. The daemon now
//! becomes the canonical writer; M9 will migrate the rest of the
//! producer sites.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use ah_core::EventStoragePolicy;
use ah_core::task_manager_wire::TaskManagerMessage;
use ah_rest_api_contract::{SessionEvent, SessionLogLevel};
use ah_rest_server::ahr_events::AhrEventWriterRegistry;
use ah_rest_server::tray_metrics::TokenRateAggregator;
use anyhow::{Context, Result, bail};
use tokio::net::UnixStream;
use tracing::{debug, warn};

/// Owns the shared `AhrEventWriterRegistry` and dispatches incoming
/// `TaskManagerMessage` frames to the per-session AHR writer.
///
/// Cheap to clone (internally an `Arc`). Construct one at daemon startup
/// and hand a clone to each accept handler.
#[derive(Clone)]
pub struct RecordingAggregator {
    inner: Arc<RecordingAggregatorInner>,
}

struct RecordingAggregatorInner {
    registry: AhrEventWriterRegistry,
    next_event_idx: AtomicU32,
    tray_metrics: Option<Arc<TokenRateAggregator>>,
}

impl RecordingAggregator {
    /// Create a new aggregator writing to `recordings_dir`.
    ///
    /// The policy is fixed at `EventStoragePolicy::AhrOnly` here; the
    /// daemon-hosted REST server uses its own (configurable) writer
    /// against the same recordings dir, but the aggregator is only
    /// responsible for AHR writes — it does not own any SQLite handle.
    pub fn new(recordings_dir: PathBuf) -> Self {
        Self::with_tray_metrics(recordings_dir, None)
    }

    /// M8: build an aggregator that also pipes every recorded
    /// `SessionEvent` into a shared [`TokenRateAggregator`] so the
    /// daemon-hosted REST server can serve the tray SSE feed.
    pub fn with_tray_metrics(
        recordings_dir: PathBuf,
        tray_metrics: Option<Arc<TokenRateAggregator>>,
    ) -> Self {
        let registry = AhrEventWriterRegistry::new(recordings_dir, EventStoragePolicy::AhrOnly);
        Self {
            inner: Arc::new(RecordingAggregatorInner {
                registry,
                next_event_idx: AtomicU32::new(0),
                tray_metrics,
            }),
        }
    }

    /// Borrow the underlying registry. Useful for callers that want to
    /// finalize sessions explicitly; not used by `handle_connection`.
    pub fn registry(&self) -> &AhrEventWriterRegistry {
        &self.inner.registry
    }

    /// Read frames from `stream` until EOF, writing each one to the
    /// session's `events.ahr` file. The first frame MUST be
    /// `TaskManagerMessage::RegisterSession { session_id }`; otherwise
    /// the function returns an error and the caller is expected to drop
    /// the stream.
    pub async fn handle_connection(&self, mut stream: UnixStream) -> Result<()> {
        let first = TaskManagerMessage::read_from(&mut stream)
            .await
            .context("reading RegisterSession handshake from recorder")?;

        let session_id = match first {
            TaskManagerMessage::RegisterSession(bytes) => {
                String::from_utf8(bytes).context("session id is not valid UTF-8")?
            }
            other => {
                bail!(
                    "task_manager_sock connection sent {} as opening frame; expected RegisterSession",
                    variant_name(&other)
                );
            }
        };

        debug!(session_id = %session_id, "RecordingAggregator: session registered");

        loop {
            match TaskManagerMessage::read_from(&mut stream).await {
                Ok(msg) => self.dispatch(&session_id, msg),
                Err(err) if is_eof(&err) => {
                    debug!(session_id = %session_id, "recorder closed task_manager_sock connection");
                    break;
                }
                Err(err) => {
                    warn!(
                        session_id = %session_id,
                        error = %err,
                        "task_manager_sock read failed; closing connection"
                    );
                    break;
                }
            }
        }

        // Flush any buffered events without finalizing — M9 will handle
        // session adoption across daemon restarts and requires the
        // writer to remain available for a follow-up reconnect.
        self.inner.registry.flush_session(&session_id);
        Ok(())
    }

    fn dispatch(&self, session_id: &str, msg: TaskManagerMessage) {
        match msg {
            TaskManagerMessage::SessionEvent(event) => {
                self.write_event(session_id, &event);
            }
            // PtyData / PtyResize / PtyExit / CommandChunk / ExitStatus /
            // SessionFileEvent are recorder→aggregator informational
            // frames. AhrEventWriterRegistry only persists SessionEvent
            // payloads today; M8 (tray feed) and M10 (upstream streaming)
            // will broaden the AHR coverage. For now we surface the more
            // interesting variants as Log events so they show up in the
            // aggregated `events.ahr`.
            TaskManagerMessage::CommandChunk(chunk) => {
                let level = if chunk.stream == 1 {
                    SessionLogLevel::Error
                } else {
                    SessionLogLevel::Info
                };
                let message = String::from_utf8_lossy(&chunk.data).to_string();
                let tool_execution_id = String::from_utf8_lossy(&chunk.execution_id).to_string();
                let ts = chrono::Utc::now().timestamp_millis() as u64;
                let event = SessionEvent::log(level, message, Some(tool_execution_id), ts);
                self.write_event(session_id, &event);
            }
            TaskManagerMessage::PtyExit(code) => {
                let ts = chrono::Utc::now().timestamp_millis() as u64;
                let event = SessionEvent::log(
                    SessionLogLevel::Info,
                    format!("[pty:exit] code={code}"),
                    None,
                    ts,
                );
                self.write_event(session_id, &event);
            }
            TaskManagerMessage::ExitStatus(code) => {
                let ts = chrono::Utc::now().timestamp_millis() as u64;
                let event = SessionEvent::log(
                    SessionLogLevel::Info,
                    format!("[exit] status={code}"),
                    None,
                    ts,
                );
                self.write_event(session_id, &event);
            }
            // TODO(M8/M10): persist PtyData/PtyResize/SessionFileEvent
            // through the AHR writer once the AhrEventWriterRegistry API
            // accepts non-SessionEvent payloads.
            TaskManagerMessage::PtyData(_)
            | TaskManagerMessage::PtyResize(_)
            | TaskManagerMessage::SessionFileEvent(_) => {
                debug!(
                    session_id = %session_id,
                    "Ignoring non-event task_manager_sock frame in M7 aggregator (covered in M8/M10)"
                );
            }
            // Server-→-recorder messages should not arrive on the
            // aggregator's listener. Log + drop rather than rejecting
            // the whole connection.
            TaskManagerMessage::InjectInput(_) | TaskManagerMessage::Signal(_) => {
                warn!(
                    session_id = %session_id,
                    "Discarding server-to-recorder frame received on task_manager_sock"
                );
            }
            TaskManagerMessage::RegisterSession(_) => {
                // Two RegisterSessions in a row is illegal; the aggregator
                // routes per-connection, not per-message. Log and drop.
                warn!(
                    session_id = %session_id,
                    "Discarding duplicate RegisterSession frame; one connection serves one session"
                );
            }
        }
    }

    fn write_event(&self, session_id: &str, event: &SessionEvent) {
        if let Some(tray) = self.inner.tray_metrics.as_ref() {
            tray.record_event(session_id, event);
        }
        let idx = self.inner.next_event_idx.fetch_add(1, Ordering::Relaxed);
        if let Err(err) = self.inner.registry.write_event(session_id, event, idx) {
            warn!(
                session_id = %session_id,
                error = %err,
                "RecordingAggregator: AHR write failed"
            );
        }
    }
}

fn variant_name(msg: &TaskManagerMessage) -> &'static str {
    match msg {
        TaskManagerMessage::SessionEvent(_) => "SessionEvent",
        TaskManagerMessage::InjectInput(_) => "InjectInput",
        TaskManagerMessage::PtyData(_) => "PtyData",
        TaskManagerMessage::PtyResize(_) => "PtyResize",
        TaskManagerMessage::CommandChunk(_) => "CommandChunk",
        TaskManagerMessage::PtyExit(_) => "PtyExit",
        TaskManagerMessage::Signal(_) => "Signal",
        TaskManagerMessage::ExitStatus(_) => "ExitStatus",
        TaskManagerMessage::SessionFileEvent(_) => "SessionFileEvent",
        TaskManagerMessage::RegisterSession(_) => "RegisterSession",
    }
}

fn is_eof(err: &std::io::Error) -> bool {
    matches!(
        err.kind(),
        std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::ConnectionAborted
    )
}

/// Default recordings root: honors `AH_RECORDINGS_DIR`, otherwise
/// `${data_dir}/agent-harbor/recordings/`.
pub fn default_recordings_dir() -> PathBuf {
    if let Ok(p) = std::env::var("AH_RECORDINGS_DIR") {
        return PathBuf::from(p);
    }
    if let Ok(ah_home) = std::env::var("AH_HOME") {
        return PathBuf::from(ah_home).join("recordings");
    }
    let base = dirs::data_dir().unwrap_or_else(|| {
        dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".local")
            .join("share")
    });
    base.join("agent-harbor").join("recordings")
}

/// Producer-side helper: ensure the unified daemon is running, then open a
/// fresh `UnixStream` connected to its `task_manager_sock` and send the
/// initial `RegisterSession` handshake.
///
/// The discovery contract is identical to the M3 control-socket helper:
/// 1. Call [`crate::client::ensure_daemon_running`] for liveness +
///    auto-spawn on the control socket.
/// 2. Read `daemon.pid` to learn the daemon-bound `task_manager_sock`
///    path. Errors out if the daemon was started without recording.
/// 3. Connect to that path and write the [`TaskManagerMessage::RegisterSession`]
///    frame announcing `session_id`.
///
/// Returns the connected stream, ready for the caller to write further
/// `TaskManagerMessage` frames. M9 will add idempotent reconnect support
/// using the same opening message.
#[cfg(unix)]
pub async fn connect_recorder_to_daemon(
    pid_file_path: PathBuf,
    control_sock_path: PathBuf,
    spawn_args: Vec<std::ffi::OsString>,
    spawn_env: Vec<(std::ffi::OsString, std::ffi::OsString)>,
    session_id: &str,
) -> Result<UnixStream> {
    let opts = crate::client::EnsureDaemonOptions {
        pid_file_path: pid_file_path.clone(),
        control_sock_path,
        spawn_args,
        spawn_env,
        overall_timeout: std::time::Duration::from_secs(5),
    };
    let control = crate::client::ensure_daemon_running(opts).await?;
    drop(control);

    let pid = crate::pidfile::read_pid_file(&pid_file_path)
        .with_context(|| format!("reading PID file {}", pid_file_path.display()))?;
    let tm_sock = pid.task_manager_sock.ok_or_else(|| {
        anyhow::anyhow!(
            "daemon at {} did not advertise task_manager_sock; was --no-recording set?",
            pid_file_path.display()
        )
    })?;

    let mut stream = UnixStream::connect(&tm_sock).await.with_context(|| {
        format!(
            "connecting to daemon task_manager_sock at {}",
            tm_sock.display()
        )
    })?;
    let frame = TaskManagerMessage::RegisterSession(session_id.as_bytes().to_vec());
    use tokio::io::AsyncWriteExt;
    let bytes = frame.to_length_prefixed_bytes();
    stream.write_all(&bytes).await.context("sending RegisterSession handshake")?;
    Ok(stream)
}

/// Test variant of [`connect_recorder_to_daemon`] that uses
/// [`crate::client::ensure_daemon_running_for_tests`] under the hood, so
/// the spawn step runs in-process. Mirrors the production helper's
/// post-discovery behavior (read PID file, connect to `task_manager_sock`,
/// send `RegisterSession`).
#[cfg(unix)]
#[doc(hidden)]
pub async fn connect_recorder_to_daemon_for_tests<F, Fut>(
    pid_file_path: PathBuf,
    control_sock_path: PathBuf,
    session_id: &str,
    inproc_daemon: F,
) -> Result<UnixStream>
where
    F: FnOnce(crate::client::EnsureDaemonOptions) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = Result<()>> + Send + 'static,
{
    let opts = crate::client::EnsureDaemonOptions {
        pid_file_path: pid_file_path.clone(),
        control_sock_path,
        spawn_args: vec!["unused-by-tests".into()],
        spawn_env: Vec::new(),
        overall_timeout: std::time::Duration::from_secs(5),
    };
    let control = crate::client::ensure_daemon_running_for_tests(opts, inproc_daemon).await?;
    drop(control);

    // Wait briefly for the daemon to publish task_manager_sock in the
    // PID file (it's written after the control sock binds).
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    let tm_sock = loop {
        if let Ok(pid) = crate::pidfile::read_pid_file(&pid_file_path) {
            if let Some(p) = pid.task_manager_sock.clone() {
                if p.exists() {
                    break p;
                }
            }
        }
        if std::time::Instant::now() >= deadline {
            bail!(
                "daemon did not publish task_manager_sock within 2s (path: {})",
                pid_file_path.display()
            );
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    };

    let mut stream = UnixStream::connect(&tm_sock).await.with_context(|| {
        format!(
            "connecting to daemon task_manager_sock at {}",
            tm_sock.display()
        )
    })?;
    let frame = TaskManagerMessage::RegisterSession(session_id.as_bytes().to_vec());
    use tokio::io::AsyncWriteExt;
    let bytes = frame.to_length_prefixed_bytes();
    stream.write_all(&bytes).await.context("sending RegisterSession handshake")?;
    Ok(stream)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_rest_api_contract::SessionStatus;
    use ah_rest_server::ahr_events::{events_ahr_path, reconstruct_session_events};
    use tokio::io::AsyncWriteExt;

    #[tokio::test]
    async fn first_frame_must_be_register_session() {
        let tmp = tempfile::tempdir().unwrap();
        let agg = RecordingAggregator::new(tmp.path().to_path_buf());

        let sock_path = tmp.path().join("agg.sock");
        let listener = tokio::net::UnixListener::bind(&sock_path).unwrap();

        let agg_clone = agg.clone();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            agg_clone.handle_connection(stream).await
        });

        let mut client = tokio::net::UnixStream::connect(&sock_path).await.unwrap();
        // Send a non-RegisterSession frame as the first message.
        let event = SessionEvent::status(SessionStatus::Running, 1);
        TaskManagerMessage::SessionEvent(event).write_to(&mut client).await.unwrap();
        client.shutdown().await.ok();
        drop(client);

        let result = server.await.unwrap();
        assert!(
            result.is_err(),
            "handle_connection must reject non-RegisterSession opening frames"
        );
    }

    #[tokio::test]
    async fn writes_session_events_after_register() {
        let tmp = tempfile::tempdir().unwrap();
        let agg = RecordingAggregator::new(tmp.path().to_path_buf());

        let sock_path = tmp.path().join("agg.sock");
        let listener = tokio::net::UnixListener::bind(&sock_path).unwrap();

        let agg_clone = agg.clone();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            agg_clone.handle_connection(stream).await
        });

        let mut client = tokio::net::UnixStream::connect(&sock_path).await.unwrap();
        TaskManagerMessage::RegisterSession(b"sess-A".to_vec())
            .write_to(&mut client)
            .await
            .unwrap();
        for ts in 1..=3u64 {
            let ev = SessionEvent::status(SessionStatus::Running, ts);
            TaskManagerMessage::SessionEvent(ev).write_to(&mut client).await.unwrap();
        }
        client.shutdown().await.ok();
        drop(client);

        server.await.unwrap().unwrap();

        // Drop the aggregator so the AHR writer flushes on Drop.
        drop(agg);

        let path = events_ahr_path(tmp.path(), "sess-A");
        let events = reconstruct_session_events(&path).unwrap();
        assert_eq!(events.len(), 3, "expected 3 events, got {}", events.len());
    }
}
