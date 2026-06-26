// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Command-execution wire protocol for SSH remote sessions (M3).
//!
//! This module defines the small request/response set carried on the
//! command-exec channel between the *local* passthrough recorder
//! ([`crate::passthrough_recorder::PtySource::Remote`]) and the *remote*
//! daemon's command-exec service (in `ah-remote-session-daemon`). See
//! `specs/Public/SSH-Remote-Sessions.md` §4.5 / §5.3.
//!
//! # Channel shape
//!
//! 1. The client connects to the command-exec socket and sends exactly one
//!    length-prefixed SSZ [`SpawnRequest`] (`argv`, `env`, `cwd`, initial PTY
//!    `cols`/`rows`).
//! 2. The server allocates a PTY via [`crate::pty::PtyRecorder`], launches the
//!    child, and replies with a single length-prefixed SSZ [`SpawnAck`].
//! 3. The channel then becomes a bidirectional stream of
//!    [`ah_core::task_manager_wire::TaskManagerMessage`] frames — exactly the
//!    framing the recorder already speaks:
//!    * **server → client:** [`TaskManagerMessage::PtyData`],
//!      [`TaskManagerMessage::PtyResize`], and a terminal
//!      [`TaskManagerMessage::PtyExit`] carrying the child's exit code.
//!    * **client → server:** [`TaskManagerMessage::InjectInput`] (follower
//!      keystrokes), [`TaskManagerMessage::PtyResize`] (follower resize), and
//!      [`TaskManagerMessage::Signal`] (deliver a POSIX signal / kill).
//!
//! Reusing `TaskManagerMessage` for the stream keeps the recorder's event loop
//! and the daemon's relay nearly identical to the local passthrough path; only
//! the [`SpawnRequest`]/[`SpawnAck`] handshake is new.

use ssz::{Decode, Encode};
use ssz_derive::{Decode as SszDecode, Encode as SszEncode};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// A single environment variable as a `KEY=VALUE` pair for the wire.
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct EnvVar {
    /// Variable name bytes.
    pub key: Vec<u8>,
    /// Variable value bytes.
    pub value: Vec<u8>,
}

/// Request to spawn a command under a remote PTY.
///
/// The first (and only) message the client sends before the stream begins.
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct SpawnRequest {
    /// `argv[0]` (the program) followed by its arguments. Must be non-empty.
    pub argv: Vec<Vec<u8>>,
    /// Environment variables to set for the child, as `KEY`/`VALUE` pairs.
    /// These are applied *on top of* the daemon-supplied baseline (which
    /// includes the loopback FS interpose env, see §4.6).
    pub env: Vec<EnvVar>,
    /// Working directory for the child (UTF-8 bytes). Empty = daemon default.
    pub cwd: Vec<u8>,
    /// Initial PTY width in columns.
    pub cols: u16,
    /// Initial PTY height in rows.
    pub rows: u16,
}

impl SpawnRequest {
    /// Build a [`SpawnRequest`] from typed pieces.
    pub fn new(
        command: &str,
        args: &[String],
        env: &[(String, String)],
        cwd: Option<&str>,
        cols: u16,
        rows: u16,
    ) -> Self {
        let mut argv = Vec::with_capacity(args.len() + 1);
        argv.push(command.as_bytes().to_vec());
        for a in args {
            argv.push(a.as_bytes().to_vec());
        }
        let env = env
            .iter()
            .map(|(k, v)| EnvVar {
                key: k.as_bytes().to_vec(),
                value: v.as_bytes().to_vec(),
            })
            .collect();
        Self {
            argv,
            env,
            cwd: cwd.map(|c| c.as_bytes().to_vec()).unwrap_or_default(),
            cols,
            rows,
        }
    }

    /// The program (`argv[0]`) as a lossy UTF-8 string, or empty if absent.
    pub fn program(&self) -> String {
        self.argv
            .first()
            .map(|b| String::from_utf8_lossy(b).into_owned())
            .unwrap_or_default()
    }

    /// The arguments (`argv[1..]`) as lossy UTF-8 strings.
    pub fn args(&self) -> Vec<String> {
        self.argv
            .iter()
            .skip(1)
            .map(|b| String::from_utf8_lossy(b).into_owned())
            .collect()
    }

    /// The env pairs as lossy UTF-8 `(String, String)` tuples.
    pub fn env_pairs(&self) -> Vec<(String, String)> {
        self.env
            .iter()
            .map(|e| {
                (
                    String::from_utf8_lossy(&e.key).into_owned(),
                    String::from_utf8_lossy(&e.value).into_owned(),
                )
            })
            .collect()
    }

    /// The working directory as a lossy UTF-8 string, or `None` if empty.
    pub fn cwd_str(&self) -> Option<String> {
        if self.cwd.is_empty() {
            None
        } else {
            Some(String::from_utf8_lossy(&self.cwd).into_owned())
        }
    }
}

/// Server's reply to a [`SpawnRequest`].
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct SpawnAck {
    /// `true` when the child was launched successfully and the PtyEvent stream
    /// follows; `false` when the spawn failed (`error` describes why and no
    /// stream follows — the connection is closed).
    pub ok: bool,
    /// Remote child PID (0 when unknown or on failure).
    pub pid: u32,
    /// Human-readable error message on failure (empty on success).
    pub error: Vec<u8>,
}

impl SpawnAck {
    /// A success ack carrying the child PID.
    pub fn ok(pid: u32) -> Self {
        Self {
            ok: true,
            pid,
            error: Vec::new(),
        }
    }

    /// A failure ack carrying an error message.
    pub fn err(msg: impl Into<String>) -> Self {
        Self {
            ok: false,
            pid: 0,
            error: msg.into().into_bytes(),
        }
    }

    /// The error message as a lossy UTF-8 string.
    pub fn error_str(&self) -> String {
        String::from_utf8_lossy(&self.error).into_owned()
    }
}

/// SSZ-encode a value with a 4-byte little-endian length prefix and write it.
async fn write_framed<W, T>(writer: &mut W, value: &T) -> std::io::Result<()>
where
    W: AsyncWriteExt + Unpin,
    T: Encode,
{
    let payload = value.as_ssz_bytes();
    let mut framed = (payload.len() as u32).to_le_bytes().to_vec();
    framed.extend_from_slice(&payload);
    writer.write_all(&framed).await?;
    writer.flush().await
}

/// Read a single length-prefixed SSZ value.
async fn read_framed<R, T>(reader: &mut R) -> std::io::Result<T>
where
    R: AsyncReadExt + Unpin,
    T: Decode,
{
    let mut len_buf = [0u8; 4];
    reader.read_exact(&mut len_buf).await?;
    let len = u32::from_le_bytes(len_buf) as usize;
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).await?;
    <T as Decode>::from_ssz_bytes(&buf)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, format!("{:?}", e)))
}

impl SpawnRequest {
    /// Write this request to an async writer (length-prefixed SSZ).
    pub async fn write_to<W: AsyncWriteExt + Unpin>(&self, writer: &mut W) -> std::io::Result<()> {
        write_framed(writer, self).await
    }

    /// Read a request from an async reader.
    pub async fn read_from<R: AsyncReadExt + Unpin>(reader: &mut R) -> std::io::Result<Self> {
        read_framed(reader).await
    }
}

impl SpawnAck {
    /// Write this ack to an async writer (length-prefixed SSZ).
    pub async fn write_to<W: AsyncWriteExt + Unpin>(&self, writer: &mut W) -> std::io::Result<()> {
        write_framed(writer, self).await
    }

    /// Read an ack from an async reader.
    pub async fn read_from<R: AsyncReadExt + Unpin>(reader: &mut R) -> std::io::Result<Self> {
        read_framed(reader).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// @tag ah-recorder ssh-remote-sessions m3
    /// @spec specs/Public/SSH-Remote-Sessions.md
    #[tokio::test]
    async fn spawn_request_round_trip() {
        use tokio::io::duplex;
        let req = SpawnRequest::new(
            "bash",
            &["-c".to_string(), "echo hi".to_string()],
            &[("FOO".to_string(), "bar".to_string())],
            Some("/work"),
            120,
            40,
        );
        let (mut a, mut b) = duplex(4096);
        req.write_to(&mut a).await.expect("write");
        let decoded = SpawnRequest::read_from(&mut b).await.expect("read");
        assert_eq!(decoded, req);
        assert_eq!(decoded.program(), "bash");
        assert_eq!(
            decoded.args(),
            vec!["-c".to_string(), "echo hi".to_string()]
        );
        assert_eq!(decoded.cwd_str(), Some("/work".to_string()));
        assert_eq!(
            decoded.env_pairs(),
            vec![("FOO".to_string(), "bar".to_string())]
        );
    }

    /// @tag ah-recorder ssh-remote-sessions m3
    /// @spec specs/Public/SSH-Remote-Sessions.md
    #[tokio::test]
    async fn spawn_ack_round_trip() {
        use tokio::io::duplex;
        let ok = SpawnAck::ok(4321);
        let (mut a, mut b) = duplex(1024);
        ok.write_to(&mut a).await.expect("write");
        let decoded = SpawnAck::read_from(&mut b).await.expect("read");
        assert_eq!(decoded, ok);

        let err = SpawnAck::err("no such file");
        let (mut a, mut b) = duplex(1024);
        err.write_to(&mut a).await.expect("write");
        let decoded = SpawnAck::read_from(&mut b).await.expect("read");
        assert!(!decoded.ok);
        assert_eq!(decoded.error_str(), "no such file");
    }
}
