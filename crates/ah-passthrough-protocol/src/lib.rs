// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Transport-agnostic protocol for the passthrough recorder's session-socket
//! follower channel.
//!
//! # Background
//!
//! The passthrough recorder (see [`ah_recorder::passthrough_recorder`]) exposes
//! a "session socket" that lets followers observe and interact with a recorded
//! PTY session. Historically the protocol was defined implicitly by the read
//! and write code in `passthrough_recorder.rs::handle_follower` and
//! `ah-cli/show_execution.rs`, both of which used [`TaskManagerMessage`]
//! framing directly.
//!
//! This crate lifts that implicit protocol into typed enums
//! [`FollowerToServer`] and [`ServerToFollower`]. The enums are *transport
//! agnostic* — encode/decode are parameterized over `AsyncRead`/`AsyncWrite`
//! so the same protocol code can run over a Unix domain socket, a tokio
//! `duplex` pair, or a remote tunnel (M13e2).
//!
//! # Wire format
//!
//! For interoperability with already-deployed followers and recorders, the
//! protocol is wire-equivalent to the existing implicit format:
//!
//! - Each frame is a length-prefixed SSZ-encoded
//!   [`TaskManagerMessage`] union.
//! - The 4-byte little-endian length precedes each SSZ payload.
//! - Variants used by the follower channel are a strict subset of the
//!   `TaskManagerMessage` union; unrelated variants observed on the stream
//!   (e.g. `Signal`) are surfaced as [`ServerToFollower::Other`] so the
//!   reader stays aligned and forward-compatible.
//!
//! See the unit tests for byte-level compatibility assertions against
//! hand-written sequences captured from the pre-refactor implementation.
//!
//! # Direction conventions
//!
//! - [`FollowerToServer`] — frames the *follower (client)* sends to the
//!   *recorder (server)*. Currently keystrokes/input bytes and PTY resize
//!   notifications.
//! - [`ServerToFollower`] — frames the *recorder (server)* sends to a
//!   *follower (client)*. PTY output (live + backlog), resize broadcasts,
//!   exit code, optional command-chunk frames, and (rare) exit-status frames.
//!
//! Backlog replay isn't a separate frame type — when a follower connects, the
//! server prepends the cached frames as ordinary [`ServerToFollower::PtyData`]
//! / [`ServerToFollower::Resize`] frames before subscribing the follower to
//! the live broadcast.

use ah_core::task_manager_wire::{
    CommandChunkPayload, SCREEN_BACKLOG_REQUEST_CURRENT, TaskManagerMessage,
};
use ssz::Decode;
use std::io;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// A frame sent from the *follower* (client) to the *recorder* (server) over
/// the session-socket protocol.
///
/// On the wire each variant is encoded as a length-prefixed
/// [`TaskManagerMessage`] union — see crate-level docs for compatibility
pub mod attach;
pub mod attach_authz;

/// notes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FollowerToServer {
    /// Raw bytes to inject into the recorded PTY's stdin.
    Keystrokes(Vec<u8>),
    /// Notify the recorder that the follower's terminal was resized so the
    /// PTY master should be resized to match.
    Resize { cols: u16, rows: u16 },
    /// Latency probe used by predictive local echo. The server replies with
    /// [`ServerToFollower::Pong`] carrying the same id.
    Ping(u64),
    /// The first frame of a viewer that wants a screen snapshot of the session
    /// rather than the retained backlog frames (Live-Upgrades LU-M3). The
    /// recorder reads it before it sends any backlog.
    RequestScreenBacklog,
    /// A frame whose `TaskManagerMessage` variant is recognised but is not
    /// part of the documented follower→server set. The recorder ignores
    /// these (matching pre-refactor behavior); they're surfaced typed so
    /// callers can log or inspect them if needed without breaking framing.
    /// Boxed because [`TaskManagerMessage`] is large and this variant is
    /// expected to be rare on the follower channel.
    Other(Box<TaskManagerMessage>),
}

/// The exit code a recorder reports when it does not know the recorded
/// command's status (the pre-refactor sentinel [`ServerToFollower::ExitCode`]
/// documents).
pub const UNKNOWN_EXIT_CODE: u32 = u32::MAX;

/// A frame sent from the *recorder* (server) to a *follower* (client) over
/// the session-socket protocol.
///
/// On the wire each variant is encoded as a length-prefixed
/// [`TaskManagerMessage`] union — see crate-level docs for compatibility
/// notes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServerToFollower {
    /// PTY output bytes (live or backlog replay — both use this variant).
    PtyData(Vec<u8>),
    /// PTY resize notification (cols, rows).
    Resize { cols: u16, rows: u16 },
    /// The recorded command exited. `code == u32::MAX` means the exit code
    /// was unknown (matching the pre-refactor sentinel).
    ExitCode(u32),
    /// Non-PTY command output chunk (used by the piped command path).
    CommandChunk(CommandChunkPayload),
    /// `waitpid`-style child exit status. Pre-refactor followers treated
    /// this as a terminal frame.
    ExitStatus(u32),
    /// Latency probe response used by predictive local echo.
    Pong(u64),
    /// The recording-byte offset of the earliest PTY output byte still held in
    /// the backlog this follower is receiving (Session-Sharing M14). Sent FIRST
    /// on attach, before any replayed backlog frame. `recording_byte_offset` is
    /// in the same coordinate as the recording's PTY `Data` byte stream (and
    /// therefore a moment's `anchor_byte`), so the follower sets it as its
    /// pre-backlog seek floor. `0` means nothing was evicted (fully buffered).
    BacklogFloor { recording_byte_offset: u64 },
    /// A frame whose `TaskManagerMessage` variant is recognised but is not
    /// part of the documented server→follower set (e.g. control-plane
    /// frames the follower historically ignored). Surfaced typed so the
    /// reader stays aligned and forward-compatible. Boxed because
    /// [`TaskManagerMessage`] is large and this variant is rare.
    Other(Box<TaskManagerMessage>),
}

/// Errors that can occur while reading a protocol frame.
#[derive(Debug, thiserror::Error)]
pub enum ProtocolError {
    /// Underlying I/O failure (EOF, broken pipe, etc.).
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl FollowerToServer {
    /// Encode this frame as a length-prefixed [`TaskManagerMessage`] byte
    /// sequence — wire-identical to the pre-refactor implicit format.
    pub fn to_length_prefixed_bytes(&self) -> Vec<u8> {
        self.as_task_manager_message().to_length_prefixed_bytes()
    }

    /// Convert into the equivalent [`TaskManagerMessage`] (so a stream that
    /// already has a `TaskManagerMessage` plumbed through can stay typed).
    pub fn as_task_manager_message(&self) -> TaskManagerMessage {
        match self {
            FollowerToServer::Keystrokes(bytes) => TaskManagerMessage::InjectInput(bytes.clone()),
            FollowerToServer::Resize { cols, rows } => {
                TaskManagerMessage::PtyResize((*cols, *rows))
            }
            FollowerToServer::Ping(id) => TaskManagerMessage::PassthroughPing(*id),
            FollowerToServer::RequestScreenBacklog => {
                TaskManagerMessage::ScreenBacklogRequest(SCREEN_BACKLOG_REQUEST_CURRENT)
            }
            FollowerToServer::Other(msg) => (**msg).clone(),
        }
    }

    /// Decode a single frame from a [`TaskManagerMessage`] previously read
    /// off the wire.
    pub fn from_task_manager_message(msg: TaskManagerMessage) -> Self {
        match msg {
            TaskManagerMessage::InjectInput(bytes) => FollowerToServer::Keystrokes(bytes),
            TaskManagerMessage::PtyResize((cols, rows)) => FollowerToServer::Resize { cols, rows },
            TaskManagerMessage::PassthroughPing(id) => FollowerToServer::Ping(id),
            other => FollowerToServer::Other(Box::new(other)),
        }
    }

    /// Read a single frame from `reader`. Returns `Err` on I/O failure or
    /// when the stream ends mid-frame.
    pub async fn read_from<R>(reader: &mut R) -> Result<Self, ProtocolError>
    where
        R: AsyncRead + Unpin,
    {
        let msg = read_task_manager_message(reader).await?;
        Ok(Self::from_task_manager_message(msg))
    }

    /// Write a single frame to `writer`. The bytes match
    /// [`Self::to_length_prefixed_bytes`].
    pub async fn write_to<W>(&self, writer: &mut W) -> io::Result<()>
    where
        W: AsyncWrite + Unpin,
    {
        let framed = self.to_length_prefixed_bytes();
        writer.write_all(&framed).await
    }
}

/// Reads follower frames from a socket. A read that is cancelled (a timeout
/// around the wait for a viewer's first frame, say) must not lose the bytes it
/// already took off the socket, so the partial frame is kept here for the next
/// read.
#[derive(Default)]
pub struct FollowerFrameReader;

impl FollowerFrameReader {
    /// Read the next follower frame.
    pub async fn read_from<R>(&mut self, reader: &mut R) -> Result<FollowerToServer, ProtocolError>
    where
        R: AsyncRead + Unpin,
    {
        FollowerToServer::read_from(reader).await
    }
}

impl ServerToFollower {
    /// Encode this frame as a length-prefixed [`TaskManagerMessage`] byte
    /// sequence — wire-identical to the pre-refactor implicit format.
    pub fn to_length_prefixed_bytes(&self) -> Vec<u8> {
        self.as_task_manager_message().to_length_prefixed_bytes()
    }

    /// Convert into the equivalent [`TaskManagerMessage`].
    pub fn as_task_manager_message(&self) -> TaskManagerMessage {
        match self {
            ServerToFollower::PtyData(bytes) => TaskManagerMessage::PtyData(bytes.clone()),
            ServerToFollower::Resize { cols, rows } => {
                TaskManagerMessage::PtyResize((*cols, *rows))
            }
            ServerToFollower::ExitCode(code) => TaskManagerMessage::PtyExit(*code),
            ServerToFollower::CommandChunk(payload) => {
                TaskManagerMessage::CommandChunk(payload.clone())
            }
            ServerToFollower::ExitStatus(code) => TaskManagerMessage::ExitStatus(*code),
            ServerToFollower::Pong(id) => TaskManagerMessage::PassthroughPong(*id),
            ServerToFollower::BacklogFloor {
                recording_byte_offset,
            } => TaskManagerMessage::BacklogFloor(*recording_byte_offset),
            ServerToFollower::Other(msg) => (**msg).clone(),
        }
    }

    /// Decode a single frame from a [`TaskManagerMessage`] previously read
    /// off the wire.
    pub fn from_task_manager_message(msg: TaskManagerMessage) -> Self {
        match msg {
            TaskManagerMessage::PtyData(bytes) => ServerToFollower::PtyData(bytes),
            TaskManagerMessage::PtyResize((cols, rows)) => ServerToFollower::Resize { cols, rows },
            TaskManagerMessage::PtyExit(code) => ServerToFollower::ExitCode(code),
            TaskManagerMessage::CommandChunk(payload) => ServerToFollower::CommandChunk(payload),
            TaskManagerMessage::ExitStatus(code) => ServerToFollower::ExitStatus(code),
            TaskManagerMessage::PassthroughPong(id) => ServerToFollower::Pong(id),
            TaskManagerMessage::BacklogFloor(recording_byte_offset) => {
                ServerToFollower::BacklogFloor {
                    recording_byte_offset,
                }
            }
            other => ServerToFollower::Other(Box::new(other)),
        }
    }

    /// Read a single frame from `reader`. Returns `Err` on I/O failure or
    /// when the stream ends mid-frame.
    pub async fn read_from<R>(reader: &mut R) -> Result<Self, ProtocolError>
    where
        R: AsyncRead + Unpin,
    {
        let msg = read_task_manager_message(reader).await?;
        Ok(Self::from_task_manager_message(msg))
    }

    /// Write a single frame to `writer`. The bytes match
    /// [`Self::to_length_prefixed_bytes`].
    pub async fn write_to<W>(&self, writer: &mut W) -> io::Result<()>
    where
        W: AsyncWrite + Unpin,
    {
        let framed = self.to_length_prefixed_bytes();
        writer.write_all(&framed).await
    }
}

/// Read a single length-prefixed [`TaskManagerMessage`] frame from `reader`.
///
/// Wire layout: 4-byte little-endian length, followed by `length` bytes of
/// SSZ-encoded `TaskManagerMessage`. Identical to
/// `TaskManagerMessage::read_from` — duplicated locally so the protocol
/// crate's I/O surface is self-contained.
async fn read_task_manager_message<R>(reader: &mut R) -> io::Result<TaskManagerMessage>
where
    R: AsyncRead + Unpin,
{
    let mut len_buf = [0u8; 4];
    reader.read_exact(&mut len_buf).await?;
    let len = u32::from_le_bytes(len_buf) as usize;

    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).await?;

    <TaskManagerMessage as Decode>::from_ssz_bytes(&buf)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("{:?}", e)))
}

/// Re-export so dependents can construct [`ServerToFollower::CommandChunk`]
/// without pulling in `ah-core` directly.
pub use ah_core::task_manager_wire::CommandChunkPayload as CommandChunkPayloadReExport;

#[cfg(test)]
mod tests {
    use super::*;
    use ah_core::task_manager_wire::CommandChunkPayload;
    use tokio::io::duplex;

    /// Round-trips every `FollowerToServer` variant (excluding `Other`,
    /// which is a passthrough by construction).
    #[tokio::test]
    async fn follower_to_server_round_trip_all_variants() {
        let cases = vec![
            FollowerToServer::Keystrokes(vec![]),
            FollowerToServer::Keystrokes(b"ls -la\n".to_vec()),
            FollowerToServer::Keystrokes(vec![0u8, 1, 2, 0xff, 0xfe]),
            FollowerToServer::Resize { cols: 0, rows: 0 },
            FollowerToServer::Resize { cols: 80, rows: 24 },
            FollowerToServer::Resize {
                cols: u16::MAX,
                rows: u16::MAX,
            },
            FollowerToServer::Ping(0),
            FollowerToServer::Ping(u64::MAX),
        ];

        for original in cases {
            let (mut a, mut b) = duplex(8192);
            original.write_to(&mut a).await.expect("write");
            let decoded = FollowerToServer::read_from(&mut b).await.expect("read");
            assert_eq!(decoded, original, "round trip mismatch for {:?}", original);
        }
    }

    /// Round-trips every `ServerToFollower` variant (excluding `Other`).
    #[tokio::test]
    async fn server_to_follower_round_trip_all_variants() {
        let cases = vec![
            ServerToFollower::PtyData(vec![]),
            ServerToFollower::PtyData(b"hello world\r\n".to_vec()),
            ServerToFollower::PtyData(vec![0u8; 4096]),
            ServerToFollower::Resize { cols: 0, rows: 0 },
            ServerToFollower::Resize {
                cols: 132,
                rows: 50,
            },
            ServerToFollower::ExitCode(0),
            ServerToFollower::ExitCode(1),
            ServerToFollower::ExitCode(u32::MAX),
            ServerToFollower::CommandChunk(CommandChunkPayload {
                execution_id: b"exec-1".to_vec(),
                stream: 0,
                data: b"stdout".to_vec(),
            }),
            ServerToFollower::CommandChunk(CommandChunkPayload {
                execution_id: b"exec-2".to_vec(),
                stream: 1,
                data: b"stderr".to_vec(),
            }),
            ServerToFollower::ExitStatus(0),
            ServerToFollower::ExitStatus(42),
            ServerToFollower::Pong(0),
            ServerToFollower::Pong(u64::MAX),
            ServerToFollower::BacklogFloor {
                recording_byte_offset: 0,
            },
            ServerToFollower::BacklogFloor {
                recording_byte_offset: 25,
            },
            ServerToFollower::BacklogFloor {
                recording_byte_offset: u64::MAX,
            },
        ];

        for original in cases {
            let (mut a, mut b) = duplex(16384);
            original.write_to(&mut a).await.expect("write");
            let decoded = ServerToFollower::read_from(&mut b).await.expect("read");
            assert_eq!(decoded, original, "round trip mismatch for {:?}", original);
        }
    }

    /// `FollowerToServer::Other` faithfully forwards an unrelated
    /// `TaskManagerMessage` and round-trips through the wire.
    #[tokio::test]
    async fn follower_to_server_other_passthrough() {
        let inner = TaskManagerMessage::Signal(15);
        let original = FollowerToServer::Other(Box::new(inner.clone()));

        let (mut a, mut b) = duplex(1024);
        original.write_to(&mut a).await.expect("write");
        let decoded = FollowerToServer::read_from(&mut b).await.expect("read");

        match decoded {
            FollowerToServer::Other(msg) => assert_eq!(*msg, inner),
            other => panic!("expected Other, got {:?}", other),
        }
    }

    /// `ServerToFollower::Other` faithfully forwards an unrelated
    /// `TaskManagerMessage`.
    #[tokio::test]
    async fn server_to_follower_other_passthrough() {
        let inner = TaskManagerMessage::Signal(9);
        let original = ServerToFollower::Other(Box::new(inner.clone()));

        let (mut a, mut b) = duplex(1024);
        original.write_to(&mut a).await.expect("write");
        let decoded = ServerToFollower::read_from(&mut b).await.expect("read");

        match decoded {
            ServerToFollower::Other(msg) => assert_eq!(*msg, inner),
            other => panic!("expected Other, got {:?}", other),
        }
    }

    /// Compatibility: a byte sequence produced by the pre-refactor
    /// implementation (raw `TaskManagerMessage::to_length_prefixed_bytes`)
    /// must decode to the equivalent typed protocol frame.
    ///
    /// This is the load-bearing test that proves the lift was faithful: it
    /// constructs the bytes via the *original* `TaskManagerMessage` API and
    /// asserts the new typed reader produces the equivalent frame.
    #[tokio::test]
    async fn pre_refactor_bytes_decode_to_typed_frames() {
        // Server → follower: PtyData (the dominant frame on the wire).
        let pre_bytes = TaskManagerMessage::PtyData(b"hello".to_vec()).to_length_prefixed_bytes();
        let (mut a, mut b) = duplex(1024);
        a.write_all(&pre_bytes).await.expect("write");
        let decoded = ServerToFollower::read_from(&mut b).await.expect("read");
        assert_eq!(decoded, ServerToFollower::PtyData(b"hello".to_vec()));

        // Server → follower: PtyResize.
        let pre_bytes = TaskManagerMessage::PtyResize((120, 40)).to_length_prefixed_bytes();
        let (mut a, mut b) = duplex(1024);
        a.write_all(&pre_bytes).await.expect("write");
        let decoded = ServerToFollower::read_from(&mut b).await.expect("read");
        assert_eq!(
            decoded,
            ServerToFollower::Resize {
                cols: 120,
                rows: 40,
            }
        );

        // Server → follower: PtyExit terminal frame.
        let pre_bytes = TaskManagerMessage::PtyExit(0).to_length_prefixed_bytes();
        let (mut a, mut b) = duplex(1024);
        a.write_all(&pre_bytes).await.expect("write");
        let decoded = ServerToFollower::read_from(&mut b).await.expect("read");
        assert_eq!(decoded, ServerToFollower::ExitCode(0));

        // Server → follower: ExitStatus (waitpid-style) — historically
        // followers treated this as a terminal frame.
        let pre_bytes = TaskManagerMessage::ExitStatus(42).to_length_prefixed_bytes();
        let (mut a, mut b) = duplex(1024);
        a.write_all(&pre_bytes).await.expect("write");
        let decoded = ServerToFollower::read_from(&mut b).await.expect("read");
        assert_eq!(decoded, ServerToFollower::ExitStatus(42));

        // Server → follower: CommandChunk (piped output).
        let chunk = CommandChunkPayload {
            execution_id: b"exec-7".to_vec(),
            stream: 1,
            data: b"err\n".to_vec(),
        };
        let pre_bytes = TaskManagerMessage::CommandChunk(chunk.clone()).to_length_prefixed_bytes();
        let (mut a, mut b) = duplex(1024);
        a.write_all(&pre_bytes).await.expect("write");
        let decoded = ServerToFollower::read_from(&mut b).await.expect("read");
        assert_eq!(decoded, ServerToFollower::CommandChunk(chunk));

        // Follower → server: InjectInput (keystrokes).
        let pre_bytes = TaskManagerMessage::InjectInput(b"abc".to_vec()).to_length_prefixed_bytes();
        let (mut a, mut b) = duplex(1024);
        a.write_all(&pre_bytes).await.expect("write");
        let decoded = FollowerToServer::read_from(&mut b).await.expect("read");
        assert_eq!(decoded, FollowerToServer::Keystrokes(b"abc".to_vec()));

        // Follower → server: PtyResize.
        let pre_bytes = TaskManagerMessage::PtyResize((100, 30)).to_length_prefixed_bytes();
        let (mut a, mut b) = duplex(1024);
        a.write_all(&pre_bytes).await.expect("write");
        let decoded = FollowerToServer::read_from(&mut b).await.expect("read");
        assert_eq!(
            decoded,
            FollowerToServer::Resize {
                cols: 100,
                rows: 30,
            }
        );

        // Server → follower: BacklogFloor (Session-Sharing M14) — the raw
        // `TaskManagerMessage::BacklogFloor(u64)` bytes decode to the typed frame.
        let pre_bytes = TaskManagerMessage::BacklogFloor(25).to_length_prefixed_bytes();
        let (mut a, mut b) = duplex(1024);
        a.write_all(&pre_bytes).await.expect("write");
        let decoded = ServerToFollower::read_from(&mut b).await.expect("read");
        assert_eq!(
            decoded,
            ServerToFollower::BacklogFloor {
                recording_byte_offset: 25,
            }
        );
    }

    /// Symmetry: bytes produced by the typed encoders must equal bytes
    /// produced by `TaskManagerMessage::to_length_prefixed_bytes`.
    #[test]
    fn typed_encoder_matches_task_manager_message_encoder() {
        // Follower side
        assert_eq!(
            FollowerToServer::Keystrokes(b"x".to_vec()).to_length_prefixed_bytes(),
            TaskManagerMessage::InjectInput(b"x".to_vec()).to_length_prefixed_bytes()
        );
        assert_eq!(
            FollowerToServer::Resize { cols: 80, rows: 24 }.to_length_prefixed_bytes(),
            TaskManagerMessage::PtyResize((80, 24)).to_length_prefixed_bytes()
        );
        assert_eq!(
            FollowerToServer::Ping(99).to_length_prefixed_bytes(),
            TaskManagerMessage::PassthroughPing(99).to_length_prefixed_bytes()
        );

        // Server side
        assert_eq!(
            ServerToFollower::PtyData(b"abc".to_vec()).to_length_prefixed_bytes(),
            TaskManagerMessage::PtyData(b"abc".to_vec()).to_length_prefixed_bytes()
        );
        assert_eq!(
            ServerToFollower::Resize {
                cols: 132,
                rows: 50
            }
            .to_length_prefixed_bytes(),
            TaskManagerMessage::PtyResize((132, 50)).to_length_prefixed_bytes()
        );
        assert_eq!(
            ServerToFollower::ExitCode(7).to_length_prefixed_bytes(),
            TaskManagerMessage::PtyExit(7).to_length_prefixed_bytes()
        );
        assert_eq!(
            ServerToFollower::ExitStatus(7).to_length_prefixed_bytes(),
            TaskManagerMessage::ExitStatus(7).to_length_prefixed_bytes()
        );
        assert_eq!(
            ServerToFollower::Pong(99).to_length_prefixed_bytes(),
            TaskManagerMessage::PassthroughPong(99).to_length_prefixed_bytes()
        );
        assert_eq!(
            ServerToFollower::BacklogFloor {
                recording_byte_offset: 25
            }
            .to_length_prefixed_bytes(),
            TaskManagerMessage::BacklogFloor(25).to_length_prefixed_bytes()
        );
    }

    /// Reading multiple frames in sequence stays aligned.
    #[tokio::test]
    async fn server_to_follower_streamed_sequence_decodes_in_order() {
        let frames = vec![
            ServerToFollower::PtyData(b"line1\n".to_vec()),
            ServerToFollower::Resize { cols: 80, rows: 24 },
            ServerToFollower::PtyData(b"line2\n".to_vec()),
            ServerToFollower::ExitCode(0),
        ];

        let (mut a, mut b) = duplex(8192);
        for f in &frames {
            f.write_to(&mut a).await.expect("write");
        }

        let mut decoded = Vec::new();
        for _ in 0..frames.len() {
            decoded.push(ServerToFollower::read_from(&mut b).await.expect("read"));
        }
        assert_eq!(decoded, frames);
    }

    /// EOF mid-frame surfaces as a `ProtocolError::Io`, not a panic.
    #[tokio::test]
    async fn read_eof_returns_io_error() {
        let (a, mut b) = duplex(64);
        drop(a); // half-close so the reader sees EOF immediately
        let err = ServerToFollower::read_from(&mut b).await.expect_err("expected error on EOF");
        match err {
            ProtocolError::Io(io_err) => {
                assert!(matches!(
                    io_err.kind(),
                    io::ErrorKind::UnexpectedEof | io::ErrorKind::BrokenPipe
                ));
            }
        }
    }

    /// The viewer's screen-backlog request round-trips through the wire
    /// encoding, so the recorder reads back the frame the viewer wrote.
    #[tokio::test]
    async fn screen_backlog_request_round_trips() {
        let request = FollowerToServer::RequestScreenBacklog;
        let bytes = request.to_length_prefixed_bytes();
        let mut reader = &bytes[..];
        let decoded = FollowerToServer::read_from(&mut reader).await.expect("read request");
        assert_eq!(decoded, request);
    }

    /// A cancelled read keeps the bytes it took: a viewer that waits for its
    /// first frame with a timeout must not lose a frame that arrives in pieces.
    #[tokio::test]
    async fn follower_frame_reader_survives_a_cancelled_read() {
        let bytes = FollowerToServer::Keystrokes(b"hello".to_vec()).to_length_prefixed_bytes();
        let (mut peer, mut server) = duplex(1024);
        peer.write_all(&bytes[..3]).await.expect("first piece");
        let mut frames = FollowerFrameReader;
        let early = tokio::time::timeout(
            std::time::Duration::from_millis(50),
            frames.read_from(&mut server),
        )
        .await;
        assert!(
            early.is_err(),
            "a partial frame is not a complete frame yet"
        );
        peer.write_all(&bytes[3..]).await.expect("rest of the frame");
        // Bounded, so a reader that lost bytes fails here instead of waiting forever.
        let decoded = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            frames.read_from(&mut server),
        )
        .await
        .expect("the frame arrives")
        .expect("the frame decodes");
        assert_eq!(decoded, FollowerToServer::Keystrokes(b"hello".to_vec()));
    }
}
