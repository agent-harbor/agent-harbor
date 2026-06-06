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

#[cfg(unix)]
use crate::pty_utils::{PtyMasterHandle, PtyMasterReader, PtyMasterWriter};
use crate::{AhrWriter, PtyEvent, RecordingSession, WriterConfig};
#[cfg(not(windows))]
use crate::{PtyRecorder, PtyRecorderConfig};
use ah_core::task_manager_wire::TaskManagerMessage;
use ah_ipc::IpcListener;
use ah_passthrough_protocol::{FollowerToServer, ServerToFollower};
use anyhow::{Context, Result};
use std::collections::VecDeque;
#[cfg(unix)]
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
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

    /// Optional buffer to capture output content (for programmatic retrieval).
    /// If provided, all PTY output will be appended to this buffer.
    /// This is separate from the session socket backlog and persists after completion.
    pub output_buffer: Option<Arc<Mutex<Vec<u8>>>>,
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
            output_buffer: None,
        }
    }
}

/// Backlog buffer for session socket followers.
///
/// Stores already-length-prefixed `TaskManagerMessage` byte frames so they
/// can be replayed verbatim to late-joining followers without re-encoding.
#[derive(Default)]
pub struct SessionBacklog {
    frames: VecDeque<(Vec<u8>, usize)>,
    total_bytes: usize,
    max_frames: usize,
    max_bytes: usize,
}

impl SessionBacklog {
    /// Create a new backlog with the given retention limits.
    pub fn new(max_frames: usize, max_bytes: usize) -> Self {
        Self {
            frames: VecDeque::new(),
            total_bytes: 0,
            max_frames,
            max_bytes,
        }
    }

    /// Append a fully-framed (length-prefixed) byte sequence to the
    /// backlog, evicting oldest entries to satisfy the retention limits.
    pub fn push(&mut self, frame: Vec<u8>) {
        let len = frame.len();
        self.frames.push_back((frame, len));
        self.total_bytes = self.total_bytes.saturating_add(len);
        self.evict();
    }

    /// Return a clone of all currently retained frames, in arrival order.
    /// Used by `serve_follower` to replay the backlog to a new follower.
    pub fn snapshot(&self) -> Vec<Vec<u8>> {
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
        let mut listener = IpcListener::bind(path)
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
                    Ok(stream) => {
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
                        tokio::spawn(serve_follower_inner(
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

    /// Broadcast PTY data to all connected followers
    fn broadcast_data(&self, data: Vec<u8>) {
        let msg = TaskManagerMessage::PtyData(data);
        let framed = msg.to_length_prefixed_bytes();
        // Hold the backlog lock across both the push and the tx.send. A
        // late-joining follower in `serve_follower_inner` acquires the same
        // lock to atomically subscribe + snapshot, which guarantees every
        // frame is delivered exactly once (via snapshot or live, never
        // neither). Releasing the lock before the send re-opens the race
        // where a frame broadcast between a follower's snapshot and
        // subscribe is silently lost.
        if let Ok(mut bg) = self.backlog.lock() {
            bg.push(framed.clone());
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
    }

    /// Broadcast PTY resize event to all connected followers
    fn broadcast_resize(&self, cols: u16, rows: u16) {
        let msg = TaskManagerMessage::PtyResize((cols, rows));
        let framed = msg.to_length_prefixed_bytes();
        if let Ok(mut bg) = self.backlog.lock() {
            bg.push(framed.clone());
            let _ = self.tx.send(framed);
        }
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
            let _ = self.tx.send(framed);
        }
    }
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
/// 2. Spawns a writer task that drains the live broadcast channel onto the
///    follower; slow followers are dropped on send timeout or `Lagged` recv.
/// 3. Reads frames from the follower in the current task, dispatching
///    `Keystrokes` to `hub.inject_tx` and `Resize` to `hub.resize_tx` (and
///    rebroadcasting the resize to peers + backlog so late joiners learn
///    the latest geometry).
///
/// The reader returning EOF does **not** abort the writer task — the follower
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

async fn write_follower_frame<W>(writer: &mut W, frame: &[u8], send_timeout: Duration) -> bool
where
    W: AsyncWrite + Unpin,
{
    match tokio::time::timeout(send_timeout, writer.write_all(frame)).await {
        Ok(Ok(())) => {}
        Ok(Err(e)) => {
            debug!("Follower write error: {}", e);
            return false;
        }
        Err(_) => {
            debug!("Follower send timeout, evicting slow follower");
            return false;
        }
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
    let (frames, mut rx) = match backlog.lock() {
        Ok(bg) => {
            let rx = tx.subscribe();
            let frames = bg.snapshot();
            (frames, rx)
        }
        Err(_) => {
            warn!("Session backlog mutex poisoned; dropping follower");
            return;
        }
    };
    debug!("Sending {} backlog frames to new follower", frames.len());
    for frame in frames {
        if writer.write_all(&frame).await.is_err() {
            warn!("Failed to send backlog frame to follower, disconnecting");
            return;
        }
    }
    debug!("All backlog frames sent to follower");

    let (direct_tx, mut direct_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    debug!("Follower subscribed to broadcast channel");
    let _writer_task = tokio::spawn(async move {
        debug!("Follower writer task started");
        // Drop slow followers: if they miss frames (Lagged) or cannot
        // write within the timeout, close the connection.
        let send_timeout = Duration::from_millis(send_timeout_ms);
        loop {
            tokio::select! {
                Some(frame) = direct_rx.recv() => {
                    if !write_follower_frame(&mut writer, &frame, send_timeout).await {
                        break;
                    }
                }
                result = rx.recv() => {
                    match result {
                        Ok(frame) => {
                            if !write_follower_frame(&mut writer, &frame, send_timeout).await {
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
            }
        }
        debug!("Follower writer task terminated");
    });

    // Read injected input / resize instructions from follower (run concurrently with writer).
    // Using the typed [`FollowerToServer`] reader keeps framing identical
    // to the pre-refactor `TaskManagerMessage::read_from` path.
    loop {
        match FollowerToServer::read_from(&mut reader).await {
            Ok(FollowerToServer::Keystrokes(bytes)) => {
                debug!(
                    "Received {} bytes of injected input from follower",
                    bytes.len()
                );
                let _ = inject_tx.send(bytes);
            }
            Ok(FollowerToServer::Resize { cols, rows }) => {
                debug!("Received resize from follower: {}x{}", cols, rows);
                // Re-encode through the typed protocol so the broadcast frame
                // matches what other followers expect — byte-identical to
                // `TaskManagerMessage::PtyResize((c, r)).to_length_prefixed_bytes()`.
                // Same atomicity contract as `broadcast_data` etc.: hold the
                // backlog lock across both push and `tx.send`.
                let frame = ServerToFollower::Resize { cols, rows }.to_length_prefixed_bytes();
                if let Ok(mut bg) = backlog.lock() {
                    bg.push(frame.clone());
                    let _ = tx.send(frame);
                }
                let _ = resize_tx.send((cols, rows));
            }
            Ok(FollowerToServer::Ping(id)) => {
                debug!(id, "Received passthrough latency ping from follower");
                let frame = ServerToFollower::Pong(id).to_length_prefixed_bytes();
                let _ = direct_tx.send(frame);
            }
            Ok(FollowerToServer::Other(_)) => {
                // Ignore other message types from follower (matches
                // pre-refactor behavior — frames the recorder isn't expecting
                // are discarded but the framing stays aligned).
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
}

/// Passthrough recorder for PTY command execution with session socket support
pub struct PassthroughRecorder {
    #[allow(dead_code)]
    config: PassthroughRecorderConfig,
    session_socket: Option<SessionSocket>,
    pty_source: Option<PtySource>,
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

        // Create AHR writer (only if output file is specified)
        let writer = if let Some(ref path) = config.out_file {
            let writer_config = WriterConfig::default().with_brotli_quality(config.brotli_q);
            Some(AhrWriter::create(path, writer_config).context("Failed to create AHR writer")?)
        } else {
            None
        };

        // Spawn the child and obtain the PtyEvent stream. On Unix we use the
        // portable-pty PTY backend (full terminal emulation); on Windows we use
        // a piped-stdio backend because portable-pty's ConPTY backend does not
        // execute headless children reliably (the child is created but never
        // actually runs — see `specs/Public/Windows-E2E-Test-Remaining-Work.md`
        // and the diagnostic logged in commit 37fee4f6a). The piped backend
        // captures stdout/stderr byte-by-byte and feeds the same `PtyEvent`
        // channel that the Unix path uses, so the rest of the recorder
        // (RecordingSession, broadcast, .ahr writer, follower socket) is
        // identical across platforms. Limitations vs PTY: no terminal resize
        // events, no raw-tty input forwarding (we still inject bytes via the
        // child's stdin), and no terminal-control sequences from the recorder
        // (the child's own output is captured verbatim, including any ANSI
        // sequences the child emits).
        let (pty_writer, recorder_handle, child_killer, rx) = {
            #[cfg(not(windows))]
            {
                Self::spawn_pty_backend(&config)?
            }
            #[cfg(windows)]
            {
                Self::spawn_piped_backend(&config)?
            }
        };

        // Create recording session
        let mut recording_session = RecordingSession::new(
            pty_writer,
            recorder_handle,
            child_killer,
            rx,
            writer,
            None, // No terminal state tracking
        );

        // Enable event fusion buffer for snapshot/session-event correlation.
        // The fusion buffer correlates snapshots with session file events via
        // tool_use_id, enabling precise AHR timeline construction.
        // See: specs/Public/AHR-Event-Fusion.md
        let workspace_root = std::path::PathBuf::from(&config.command)
            .parent()
            .unwrap_or(std::path::Path::new("."))
            .to_path_buf();
        recording_session.enable_fusion_buffer(crate::event_fusion::FusionConfig {
            workspace_root,
            ..Default::default()
        });

        let running = Arc::new(AtomicBool::new(true));

        Ok(Self {
            config,
            session_socket,
            pty_source: Some(PtySource::Spawned(recording_session)),
            inject_rx,
            resize_rx,
            running,
        })
    }

    /// Spawn the child under a PTY using portable-pty (Unix and Linux path).
    ///
    /// Returns the PTY writer (the master's write side, for input injection),
    /// the recorder thread handle, the cloned child killer, and the receiver
    /// of `PtyEvent` produced by the capture loop in `PtyRecorder::start_capture`.
    #[cfg(not(windows))]
    fn spawn_pty_backend(
        config: &PassthroughRecorderConfig,
    ) -> Result<(
        Option<Box<dyn std::io::Write + Send>>,
        std::thread::JoinHandle<Result<()>>,
        Box<dyn portable_pty::ChildKiller + Send + Sync>,
        mpsc::UnboundedReceiver<PtyEvent>,
    )> {
        let pty_config = PtyRecorderConfig {
            cols: config.pty_cols,
            rows: config.pty_rows,
            env_vars: config.env_vars.clone(),
            ..Default::default()
        };

        let (mut recorder, rx) =
            PtyRecorder::spawn(&config.command, &config.args, pty_config)
                .context("Failed to spawn command in PTY")?;

        info!("Command spawned in PTY");

        let pty_writer = recorder.take_writer();
        let (recorder_handle, child_killer, _pty_control) =
            recorder.start_capture_and_get_killer();
        Ok((pty_writer, recorder_handle, child_killer, rx))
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
    /// `specs/Public/Command-Execution-Tracing.md` § "Platform Backends".
    #[cfg(windows)]
    fn spawn_piped_backend(
        config: &PassthroughRecorderConfig,
    ) -> Result<(
        Option<Box<dyn std::io::Write + Send>>,
        std::thread::JoinHandle<Result<()>>,
        Box<dyn portable_pty::ChildKiller + Send + Sync>,
        mpsc::UnboundedReceiver<PtyEvent>,
    )> {
        use portable_pty::ChildKiller;
        use std::io::Read;
        use std::process::{Command, Stdio};

        let mut cmd = Command::new(&config.command);
        cmd.args(&config.args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Ok(cwd) = std::env::current_dir() {
            cmd.current_dir(cwd);
        }
        for (key, value) in &config.env_vars {
            cmd.env(key, value);
        }

        let mut child = cmd
            .spawn()
            .with_context(|| format!("Failed to spawn `{}` with piped stdio", config.command))?;

        info!(pid = child.id(), "Command spawned with piped stdio (Windows)");

        let stdout = child
            .stdout
            .take()
            .expect("stdout was configured as piped");
        let stderr = child
            .stderr
            .take()
            .expect("stderr was configured as piped");
        let child_killer = ChildKiller::clone_killer(&child);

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
                        if tx_stdout
                            .send(PtyEvent::Data(buf[..n].to_vec()))
                            .is_err()
                        {
                            break;
                        }
                    }
                    Err(e) => {
                        let _ = tx_stdout
                            .send(PtyEvent::Error(format!("stdout read error: {e}")));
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
                        if tx_stderr
                            .send(PtyEvent::Data(buf[..n].to_vec()))
                            .is_err()
                        {
                            break;
                        }
                    }
                    Err(e) => {
                        let _ = tx_stderr
                            .send(PtyEvent::Error(format!("stderr read error: {e}")));
                        break;
                    }
                }
            }
        });

        let recorder_handle = std::thread::spawn(move || -> Result<()> {
            // Reader threads exit on EOF when the child closes its stdio.
            // Joining them before `child.wait()` ensures all buffered output
            // has been forwarded to the event channel before the consumer
            // sees `PtyEvent::Exit` — same ordering invariant the Unix path
            // gives us when ConPTY/PTY EOFs precede child exit.
            if let Err(e) = stdout_handle.join() {
                error!("stdout reader thread panicked: {:?}", e);
            }
            if let Err(e) = stderr_handle.join() {
                error!("stderr reader thread panicked: {:?}", e);
            }
            let status = child.wait().context("child.wait() failed")?;
            let exit_code = status.code().map(|c| c as u32);
            debug!(?exit_code, "piped child exited");
            let _ = tx.send(PtyEvent::Exit { code: exit_code });
            Ok(())
        });

        Ok((pty_writer, recorder_handle, child_killer, rx))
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

        Ok(Self {
            config,
            session_socket,
            pty_source: Some(PtySource::External { reader, writer }),
            inject_rx,
            resize_rx,
            running,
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

        let result = match pty_source {
            PtySource::Spawned(session) => self.run_spawned(session).await?,
            #[cfg(unix)]
            PtySource::External { reader, writer } => self.run_external_pty(reader, writer).await?,
        };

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

        let mut exit_status = ExitStatus { code: None };
        let mut stats = RecordingStats::new();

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
                            // Track output stats for Data events and capture to buffer
                            if let PtyEvent::Data(ref data) = pty_event {
                                stats.process_data(data);
                                // Append to output buffer if provided
                                if let Some(ref buf) = self.config.output_buffer {
                                    if let Ok(mut buf_guard) = buf.lock() {
                                        buf_guard.extend_from_slice(data);
                                    }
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

        // Flush any remaining items from the fusion buffer before finalizing
        if let Err(e) = session.flush_fusion_all() {
            warn!("Failed to flush fusion buffer: {}", e);
        }

        // Finalize recording
        info!("Finalizing recording");
        session.finalize().await.context("Failed to finalize recording")?;

        Ok(RecordingResult { exit_status, stats })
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

        let mut exit_status = ExitStatus { code: None };
        let mut stats = RecordingStats::new();
        let mut read_buf = [0u8; 4096];

        loop {
            trace!("External PTY event loop tick");

            // Check for shutdown signal
            if !self.running.load(Ordering::SeqCst) {
                info!("Received shutdown signal, terminating");
                break;
            }

            tokio::select! {
                // Handle injected input from followers
                injected = self.inject_rx.recv() => {
                    if let Some(bytes) = injected {
                        debug!("Processing injected input ({} bytes)", bytes.len());
                        let mut w = writer.lock().await;
                        if let Err(e) = w.write_all(&bytes).await {
                            error!(error = %e, "Failed to write to PTY");
                        }
                        let _ = w.flush().await;
                    }
                }

                // Handle resize events from followers
                resize = self.resize_rx.recv() => {
                    if let Some((cols, rows)) = resize {
                        debug!("Processing resize event: {}x{}", cols, rows);
                        if let Err(e) = reader.resize(cols, rows) {
                            error!(error = %e, "Failed to resize PTY");
                        }
                        // Broadcast resize to other followers
                        if let Some(sock) = self.session_socket.as_ref() {
                            sock.broadcast_resize(cols, rows);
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
                            exit_status = ExitStatus { code: None };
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
                                if let Ok(mut buf_guard) = buf.lock() {
                                    buf_guard.extend_from_slice(&data);
                                }
                            }

                            // Broadcast to session socket followers
                            if let Some(sock) = self.session_socket.as_ref() {
                                sock.broadcast_data(data);
                            }
                        }
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                            // Non-blocking read returned no data, yield briefly
                            tokio::task::yield_now().await;
                        }
                        Err(e) => {
                            error!(error = %e, "PTY read error");
                            exit_status = ExitStatus { code: None };
                            if let Some(sock) = self.session_socket.as_ref() {
                                sock.broadcast_exit(None);
                            }
                            break;
                        }
                    }
                }
            }
        }

        Ok(RecordingResult { exit_status, stats })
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

    /// Verifies SessionBacklog stores frames and tracks byte counts correctly.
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

    /// Verifies SessionBacklog evicts oldest frames when exceeding max_frames limit.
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

    #[cfg(unix)]
    use crate::pty_utils::{PtyMasterHandle, create_pty_pair, dup_fd};
    #[cfg(unix)]
    use std::os::unix::io::{AsRawFd, FromRawFd, IntoRawFd};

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

    /// Test that the external PTY mode properly handles the inject channel.
    ///
    /// This is a simpler test that verifies the inject_rx channel is wired up
    /// correctly by directly sending to the channel rather than going through
    /// the session socket protocol.
    ///
    /// NOTE: This test is currently ignored because it requires more complex
    /// timing coordination between the event loop and the inject channel.
    /// The external PTY relay functionality is validated in the integration
    /// tests in crates/ah-cli/tests.
    #[cfg(unix)]
    #[tokio::test]
    #[ignore = "Requires integration-level timing coordination; see ah-cli tests"]
    async fn test_external_pty_inject_channel() {
        let tmp_dir = tempfile::tempdir().expect("Failed to create temp dir");
        let socket_path = tmp_dir.path().join("session.sock");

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
        )
        .await
        .expect("Failed to start session socket");

        let (reader, writer) = master.split();
        let writer = Arc::new(tokio::sync::Mutex::new(writer));
        let running = Arc::new(AtomicBool::new(true));
        let shutdown_signal = running.clone();

        let mut recorder = PassthroughRecorder {
            config,
            session_socket: Some(session_socket),
            pty_source: Some(PtySource::External { reader, writer }),
            inject_rx,
            resize_rx,
            running,
        };

        // Use LocalSet since PassthroughRecorder is not Send
        let local = tokio::task::LocalSet::new();

        local
            .run_until(async move {
                // Spawn the recorder event loop in LocalSet
                let recorder_handle = tokio::task::spawn_local(async move { recorder.run().await });

                // Give the recorder time to start
                tokio::time::sleep(Duration::from_millis(50)).await;

                // Send directly to the inject channel (bypassing session socket protocol)
                inject_tx.send(b"direct inject\n".to_vec()).expect("Failed to send inject");

                // Read from the slave side to verify the input was injected
                let read_thread = std::thread::spawn(move || {
                    use std::io::Read;
                    let mut slave_file =
                        unsafe { std::fs::File::from_raw_fd(slave_dup.into_raw_fd()) };
                    let mut buf = [0u8; 64];
                    unsafe {
                        let flags = libc::fcntl(slave_file.as_raw_fd(), libc::F_GETFL);
                        libc::fcntl(
                            slave_file.as_raw_fd(),
                            libc::F_SETFL,
                            flags | libc::O_NONBLOCK,
                        );
                    }
                    let start = std::time::Instant::now();
                    while start.elapsed() < std::time::Duration::from_secs(2) {
                        match slave_file.read(&mut buf) {
                            Ok(n) if n > 0 => {
                                return Some(String::from_utf8_lossy(&buf[..n]).to_string());
                            }
                            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                                std::thread::sleep(std::time::Duration::from_millis(10));
                            }
                            _ => {}
                        }
                    }
                    None
                });

                // Wait for read result
                let result = read_thread.join().expect("Read thread panicked");

                // Signal shutdown
                shutdown_signal.store(false, Ordering::SeqCst);
                let _ = tokio::time::timeout(Duration::from_secs(1), recorder_handle).await;

                assert!(
                    result.as_ref().map(|s| s.contains("direct")).unwrap_or(false),
                    "Expected 'direct' in slave output, got: {:?}",
                    result
                );
            })
            .await;
    }
}
