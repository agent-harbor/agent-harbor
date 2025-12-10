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
//!     let exit_status = recorder.run().await?;
//!
//!     println!("Command exited with: {:?}", exit_status);
//!     Ok(())
//! }
//! ```

use crate::{AhrWriter, PtyEvent, PtyRecorder, PtyRecorderConfig, RecordingSession, WriterConfig};
use ah_core::task_manager_wire::TaskManagerMessage;
use anyhow::{Context, Result};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tokio::io::AsyncWriteExt;
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{broadcast, mpsc};
use tokio::time::Duration;
use tracing::{debug, error, info, trace, warn};

/// Configuration for the passthrough recorder
#[derive(Debug, Clone)]
pub struct PassthroughRecorderConfig {
    /// Command to execute
    pub command: String,

    /// Arguments to pass to the command
    pub args: Vec<String>,

    /// Environment variables (KEY=VALUE pairs)
    pub env_vars: Vec<(String, String)>,

    /// Path to session socket for follower connections (optional)
    pub session_socket_path: Option<PathBuf>,

    /// PTY columns
    pub pty_cols: u16,

    /// PTY rows
    pub pty_rows: u16,

    /// Output file path for .ahr recording (optional)
    pub out_file: Option<PathBuf>,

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
}

impl Default for PassthroughRecorderConfig {
    fn default() -> Self {
        Self {
            command: String::new(),
            args: Vec::new(),
            env_vars: Vec::new(),
            session_socket_path: None,
            pty_cols: 120,
            pty_rows: 40,
            out_file: None,
            brotli_q: 4,
            session_socket_max_frames: 1_024,
            session_socket_max_bytes: 4 * 1024 * 1024, // 4 MiB
            follower_send_timeout_ms: 500,
            session_socket_grace_period_ms: 5000, // 5 seconds
        }
    }
}

/// Backlog buffer for session socket followers
#[derive(Default)]
struct SessionBacklog {
    frames: VecDeque<(Vec<u8>, usize)>,
    total_bytes: usize,
    max_frames: usize,
    max_bytes: usize,
}

impl SessionBacklog {
    fn new(max_frames: usize, max_bytes: usize) -> Self {
        Self {
            frames: VecDeque::new(),
            total_bytes: 0,
            max_frames,
            max_bytes,
        }
    }

    fn push(&mut self, frame: Vec<u8>) {
        let len = frame.len();
        self.frames.push_back((frame, len));
        self.total_bytes = self.total_bytes.saturating_add(len);
        self.evict();
    }

    fn snapshot(&self) -> Vec<Vec<u8>> {
        self.frames.iter().map(|(f, _)| f.clone()).collect()
    }

    fn evict(&mut self) {
        while self.frames.len() > self.max_frames || self.total_bytes > self.max_bytes {
            if let Some((_, len)) = self.frames.pop_front() {
                self.total_bytes = self.total_bytes.saturating_sub(len);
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
    _handle: tokio::task::JoinHandle<()>,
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
    async fn start(
        path: &PathBuf,
        inject_tx: mpsc::UnboundedSender<Vec<u8>>,
        resize_tx: mpsc::UnboundedSender<(u16, u16)>,
        max_frames: usize,
        max_bytes: usize,
        send_timeout_ms: u64,
    ) -> Result<Self> {
        // Clean up any existing socket
        if path.exists() {
            let _ = std::fs::remove_file(path);
        }

        // Ensure parent directory exists
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        // Bind the socket
        let listener = UnixListener::bind(path)
            .with_context(|| format!("Failed to bind session socket at {}", path.display()))?;

        info!(path = %path.display(), "Session socket started");

        let backlog = Arc::new(Mutex::new(SessionBacklog::new(max_frames, max_bytes)));
        let (tx, _) = broadcast::channel::<Vec<u8>>(1024);

        let backlog_clone = backlog.clone();
        let tx_main = tx.clone();
        let path_clone = path.clone();

        // Spawn the accept loop
        let handle = tokio::spawn(async move {
            info!("Session socket accept loop started");
            loop {
                match listener.accept().await {
                    Ok((stream, _addr)) => {
                        debug!("New follower connected to session socket");
                        let tx_clone = tx_main.clone();
                        let backlog = backlog_clone.clone();
                        let inject_tx = inject_tx.clone();
                        let resize_tx = resize_tx.clone();

                        tokio::spawn(Self::handle_follower(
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
            _handle: handle,
        })
    }

    /// Handle a single follower connection
    async fn handle_follower(
        stream: UnixStream,
        tx: broadcast::Sender<Vec<u8>>,
        backlog: Arc<Mutex<SessionBacklog>>,
        inject_tx: mpsc::UnboundedSender<Vec<u8>>,
        resize_tx: mpsc::UnboundedSender<(u16, u16)>,
        send_timeout_ms: u64,
    ) {
        debug!("New follower connected to session socket");
        let (mut reader, mut writer) = stream.into_split();

        // Send backlog first
        let frames = backlog.lock().ok().map(|bg| bg.snapshot()).unwrap_or_default();
        debug!("Sending {} backlog frames to new follower", frames.len());
        for frame in frames {
            if writer.write_all(&frame).await.is_err() {
                warn!("Failed to send backlog frame to follower, disconnecting");
                return;
            }
        }
        debug!("All backlog frames sent to follower");

        // Subscribe for live frames
        let mut rx = tx.subscribe();
        debug!("Follower subscribed to broadcast channel");
        let _writer_task = tokio::spawn(async move {
            debug!("Follower writer task started");
            // Drop slow followers: if they miss frames (Lagged) or cannot
            // write within the timeout, close the connection.
            let send_timeout = Duration::from_millis(send_timeout_ms);
            loop {
                match rx.recv().await {
                    Ok(frame) => {
                        match tokio::time::timeout(send_timeout, writer.write_all(&frame)).await {
                            Ok(Ok(())) => {
                                // Frame written successfully
                            }
                            Ok(Err(e)) => {
                                debug!("Follower write error: {}", e);
                                break;
                            }
                            Err(_) => {
                                debug!("Follower send timeout, evicting slow follower");
                                break;
                            }
                        }
                        if let Err(e) = writer.flush().await {
                            debug!("Follower flush failed: {}", e);
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        warn!("Follower lagged by {} messages, evicting", n);
                        break;
                    }
                    Err(_) => {
                        debug!("Follower broadcast channel closed");
                        break;
                    }
                }
            }
            debug!("Follower writer task terminated");
        });

        // Read injected input / resize instructions from follower (run concurrently with writer)
        loop {
            match TaskManagerMessage::read_from(&mut reader).await {
                Ok(TaskManagerMessage::InjectInput(bytes)) => {
                    debug!(
                        "Received {} bytes of injected input from follower",
                        bytes.len()
                    );
                    let _ = inject_tx.send(bytes);
                }
                Ok(TaskManagerMessage::PtyResize((c, r))) => {
                    debug!("Received resize from follower: {}x{}", c, r);
                    let frame = TaskManagerMessage::PtyResize((c, r)).to_length_prefixed_bytes();
                    if let Ok(mut bg) = backlog.lock() {
                        bg.push(frame.clone());
                    }
                    let _ = tx.send(frame);
                    let _ = resize_tx.send((c, r));
                }
                Ok(_) => {
                    // Ignore other message types from follower
                }
                Err(_) => {
                    debug!("Follower read error, but writer continues independently");
                    // Don't abort writer_task! The follower might just be read-only.
                    // The writer will terminate when the broadcast channel closes or write fails.
                    break;
                }
            }
        }
    }

    /// Broadcast PTY data to all connected followers
    fn broadcast_data(&self, data: Vec<u8>) {
        let msg = TaskManagerMessage::PtyData(data);
        let framed = msg.to_length_prefixed_bytes();
        if let Ok(mut bg) = self.backlog.lock() {
            bg.push(framed.clone());
        }
        match self.tx.send(framed) {
            Ok(n) => {
                trace!("Broadcast sent to {} receivers", n);
            }
            Err(_) => {
                // No receivers yet, data is in backlog for when they connect
                trace!("No active receivers, data added to backlog");
            }
        }
    }

    /// Broadcast PTY resize event to all connected followers
    fn broadcast_resize(&self, cols: u16, rows: u16) {
        let msg = TaskManagerMessage::PtyResize((cols, rows));
        let framed = msg.to_length_prefixed_bytes();
        if let Ok(mut bg) = self.backlog.lock() {
            bg.push(framed.clone());
        }
        let _ = self.tx.send(framed);
    }

    /// Broadcast PTY exit event to all connected followers.
    /// This notifies followers that the command has completed so they can exit
    /// immediately rather than waiting for the socket to close (which may be
    /// delayed by the grace period).
    fn broadcast_exit(&self, exit_code: Option<u32>) {
        // Use u32::MAX to represent unknown/missing exit code
        let code = exit_code.unwrap_or(u32::MAX);
        let msg = TaskManagerMessage::PtyExit(code);
        let framed = msg.to_length_prefixed_bytes();
        if let Ok(mut bg) = self.backlog.lock() {
            bg.push(framed.clone());
        }
        let _ = self.tx.send(framed);
    }
}

/// Exit status of the recorded command
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExitStatus {
    pub code: Option<u32>,
}

impl ExitStatus {
    pub fn success(&self) -> bool {
        self.code == Some(0)
    }
}

/// Passthrough recorder for PTY command execution with session socket support
pub struct PassthroughRecorder {
    #[allow(dead_code)]
    config: PassthroughRecorderConfig,
    session_socket: Option<SessionSocket>,
    recording_session: Option<RecordingSession>,
    inject_rx: mpsc::UnboundedReceiver<Vec<u8>>,
    resize_rx: mpsc::UnboundedReceiver<(u16, u16)>,
    running: Arc<AtomicBool>,
}

impl PassthroughRecorder {
    /// Start a new passthrough recorder
    ///
    /// This creates the session socket (if configured), spawns the PTY process,
    /// and sets up the recording infrastructure. The caller must then call `run()`
    /// to begin the event loop.
    pub async fn start(config: PassthroughRecorderConfig) -> Result<Self> {
        info!(
            command = %config.command,
            args = ?config.args,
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
                )
                .await?,
            )
        } else {
            None
        };

        // Create PTY recorder configuration
        let pty_config = PtyRecorderConfig {
            cols: config.pty_cols,
            rows: config.pty_rows,
            env_vars: config.env_vars.clone(),
            ..Default::default()
        };

        // Spawn command in PTY
        let (mut recorder, rx) =
            PtyRecorder::spawn(&config.command, &config.args, pty_config.clone())
                .context("Failed to spawn command in PTY")?;

        info!("Command spawned in PTY");

        // Create AHR writer (only if output file is specified)
        let writer = if let Some(ref path) = config.out_file {
            let writer_config = WriterConfig::default().with_brotli_quality(config.brotli_q);
            Some(AhrWriter::create(path, writer_config).context("Failed to create AHR writer")?)
        } else {
            None
        };

        // Extract the PTY writer for direct use
        let pty_writer = recorder.take_writer();

        // Create recording session
        let (recorder_handle, child_killer, _pty_control) = recorder.start_capture_and_get_killer();
        let recording_session = RecordingSession::new(
            pty_writer,
            recorder_handle,
            child_killer,
            rx,
            writer,
            None, // No terminal state tracking
        );

        let running = Arc::new(AtomicBool::new(true));

        Ok(Self {
            config,
            session_socket,
            recording_session: Some(recording_session),
            inject_rx,
            resize_rx,
            running,
        })
    }

    /// Run the recorder event loop until the command exits
    ///
    /// This method blocks until the PTY process exits, processing PTY events,
    /// broadcasting to followers, and handling injected input/resize events.
    pub async fn run(&mut self) -> Result<ExitStatus> {
        let mut session =
            self.recording_session.take().context("Recording session already consumed")?;

        info!("Starting passthrough recorder event loop");

        let mut exit_status = ExitStatus { code: None };

        // Main event loop - process PTY events, injected input, and resize events
        loop {
            trace!("Recorder event loop tick");

            // Check for shutdown signal
            if !self.running.load(Ordering::SeqCst) {
                info!("Received shutdown signal, terminating");
                if let Err(e) = session.kill_child() {
                    error!("Failed to kill child process: {}", e);
                }
                break;
            }

            tokio::select! {
                // Handle injected input from followers
                injected = self.inject_rx.recv() => {
                    if let Some(bytes) = injected {
                        debug!("Processing injected input ({} bytes)", bytes.len());
                        let _ = session.write_input(&bytes);
                    }
                }

                // Handle resize events from followers
                resize = self.resize_rx.recv() => {
                    if let Some((cols, rows)) = resize {
                        debug!("Processing resize event: {}x{}", cols, rows);
                        // PTY resize would be handled here if we had pty_control
                        // For now, just log it
                        warn!("PTY resize requested but not yet implemented");
                    }
                }

                // Process PTY events
                pty_event = session.next_event() => {
                    match pty_event {
                        Some(PtyEvent::Exit { code }) => {
                            info!(?code, "Process exited");
                            exit_status = ExitStatus { code };
                            // Notify followers that command has exited so they can terminate
                            // immediately rather than waiting for the socket to close.
                            if let Some(sock) = self.session_socket.as_ref() {
                                sock.broadcast_exit(code);
                            }
                            break;
                        }
                        Some(PtyEvent::Error(err)) => {
                            error!(error = %err, "PTY error");
                        }
                        Some(pty_event) => {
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

        // Finalize recording
        info!("Finalizing recording");
        session.finalize().await.context("Failed to finalize recording")?;

        // Keep session socket open for grace period to allow late-joining followers
        if self.session_socket.is_some() && self.config.session_socket_grace_period_ms > 0 {
            let grace_period = Duration::from_millis(self.config.session_socket_grace_period_ms);
            info!(
                grace_period_ms = self.config.session_socket_grace_period_ms,
                "Keeping session socket open for grace period to allow late-joining followers"
            );
            tokio::time::sleep(grace_period).await;
            info!("Grace period ended, closing session socket");
        }

        info!(exit_code = ?exit_status.code, "Passthrough recorder completed");

        Ok(exit_status)
    }

    /// Request graceful shutdown of the recorder
    pub fn shutdown(&self) {
        info!("Shutdown requested");
        self.running.store(false, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_session_backlog() {
        let mut backlog = SessionBacklog::new(10, 1024);

        // Add some frames
        for i in 0..5 {
            backlog.push(vec![i; 10]);
        }

        assert_eq!(backlog.frames.len(), 5);
        assert_eq!(backlog.total_bytes, 50);

        // Snapshot should return all frames
        let snapshot = backlog.snapshot();
        assert_eq!(snapshot.len(), 5);
    }

    #[tokio::test]
    async fn test_session_backlog_eviction() {
        let mut backlog = SessionBacklog::new(3, 100);

        // Add more frames than max_frames
        for i in 0..10 {
            backlog.push(vec![i; 5]);
        }

        // Should be capped at max_frames
        assert!(backlog.frames.len() <= 3);
    }

    // Note: Full integration tests for PassthroughRecorder are in
    // crates/ah-cli/tests/passthrough_recorder_multi_follower.rs
    // These tests validate multi-follower support, backlog delivery,
    // and late-joiner scenarios in a real environment.
}
