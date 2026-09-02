// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared wire protocol between the task manager and recorder.
//!
//! The task manager IPC endpoint is a bidirectional stream used by
//! `ah agent record` to stream live session events back to the task manager
//! and to receive interactive control messages (e.g. injected user input)
//! while the agent is running. Messages are length‑prefixed SSZ payloads
//! using the union below.

use ah_rest_api_contract::types::SessionEvent;
use ssz::{Decode, Encode};
use ssz_derive::{Decode as SszDecode, Encode as SszEncode};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Current recorder/runner protocol version spoken by this build.
pub const RUNNER_PROTOCOL_VERSION_CURRENT: u16 = 2;

/// Oldest recorder/runner protocol version this daemon may adopt.
pub const RUNNER_PROTOCOL_VERSION_MIN_SUPPORTED: u16 = 1;

/// Return whether a runner protocol version is inside the bounded adoption
/// compatibility window.
pub const fn runner_protocol_version_supported(version: u16) -> bool {
    version >= RUNNER_PROTOCOL_VERSION_MIN_SUPPORTED && version <= RUNNER_PROTOCOL_VERSION_CURRENT
}

/// Bidirectional socket message
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
#[ssz(enum_behaviour = "union")]
#[allow(clippy::large_enum_variant)]
pub enum TaskManagerMessage {
    /// Recorder → task manager: live session event (status/log/tool/etc)
    ///
    /// Keep this payload inline: the SSZ derive used for this IPC union does
    /// not implement `Decode` for `Box<T>`, so boxing this variant would break
    /// the task-manager socket codec.
    SessionEvent(SessionEvent),
    /// Task manager → recorder: raw bytes to inject into the running PTY
    InjectInput(Vec<u8>),
    /// Recorder → task manager: raw PTY output bytes for follower/backlog
    PtyData(Vec<u8>),
    /// Recorder → task manager: terminal resize notification (cols, rows)
    PtyResize((u16, u16)),
    /// Recorder → task manager: piped command output chunk (non-PTY)
    /// `stream` is 0 = stdout, 1 = stderr.
    CommandChunk(CommandChunkPayload),
    /// Recorder → follower: command has exited with the given code.
    /// When received, followers should exit immediately rather than waiting
    /// for the socket to close (which may be delayed by grace period).
    /// The value is the exit code, or `u32::MAX` if the exit code is unknown.
    PtyExit(u32),
    /// Task manager → recorder: deliver a POSIX signal number to the child.
    Signal(u32),
    /// Recorder → task manager (and followers): child exit status (waitpid-style).
    ExitStatus(u32),
    /// Task manager → recorder: session file event for fusion buffer correlation.
    /// When the session watcher detects a tool call or other event in the agent's
    /// native session file, it forwards the event to the recorder's EventFusionBuffer
    /// for correlation with filesystem snapshots.
    /// Fields: (tool_use_id, event_kind_tag, payload_json, expects_snapshot)
    SessionFileEvent(SessionFileEventPayload),
    /// Recorder → task manager: opening handshake announcing the session id
    /// to which subsequent frames belong. Required by M7's daemon-mediated
    /// AHR aggregator so a single shared `task_manager_sock` can multiplex
    /// frames from many sessions; the daemon's accept handler uses it to
    /// route writes to the right `events.ahr` file.
    ///
    /// M9 extended this to carry a `last_event_seq` so a freshly-spawned
    /// daemon can resume aggregation from the recorder's last confirmed
    /// sequence number (idempotent registration on reconnect).
    RegisterSession(RegisterSessionPayload),
    /// Recorder → task manager: a `SessionEvent` carrying an explicit
    /// monotonic sequence number assigned by the recorder. The daemon
    /// uses this for de-duplication on reconnect: events with `seq` ≤ the
    /// last seen seq for the session are silently dropped.
    SessionEventSeq(SessionEventSeqPayload),
    /// Task manager → recorder: send a follow-up prompt to the running
    /// ACP session. The launcher (`ah agent start --agent acp`) decodes
    /// the UTF-8 bytes and calls `AcpAgentSession::send_prompt` to issue
    /// a `session/prompt` JSON-RPC request to the agent.
    ///
    /// Unlike `InjectInput` (which writes raw bytes to the agent's PTY),
    /// `SendPrompt` is a structured request that survives the JSON-RPC
    /// boundary cleanly. Tests and harnesses use this to drive multi-turn
    /// conversations without needing PTY-level access.
    SendPrompt(Vec<u8>),
    /// Follower → recorder: latency probe for predictive local echo.
    ///
    /// Appended to preserve existing SSZ union selectors. Recorders that
    /// understand the session-socket follower protocol answer with
    /// [`TaskManagerMessage::PassthroughPong`] carrying the same id.
    PassthroughPing(u64),
    /// Recorder → follower: latency probe response for predictive local echo.
    PassthroughPong(u64),
    /// Recorder/runner → task manager: opening handshake that declares the
    /// runner protocol version. Appended after every pre-M6 variant so older
    /// SSZ union selectors remain stable.
    RegisterRunner(RegisterRunnerPayload),
    /// Task manager → recorder: deliver a human answer (UTF-8 option label /
    /// free-form text) to the currently PARKED native-TUI question
    /// (Agent-Question-Automation M14 human path). Unlike `InjectInput` (raw PTY
    /// bytes), this routes to the recorder's `RecorderQuestionPipe::deliver_answer`
    /// so the answer goes through the recognize → drive → confirm cycle (a
    /// `SessionResumed { Human }` is emitted). Appended last to keep every prior
    /// SSZ union selector stable.
    DeliverQuestionAnswer(Vec<u8>),
    /// Recorder → follower: the recording-byte offset of the earliest PTY output
    /// byte still present in the session-socket backlog the follower is about to
    /// receive (Session-Sharing M14). Sent FIRST on attach, before any replayed
    /// backlog frame. The value is in the same coordinate as the recording's PTY
    /// `Data` byte stream (cumulative recorder PTY output bytes), i.e. the same
    /// coordinate as a moment's `anchor_byte`, so the follower can set its
    /// pre-backlog seek floor (`earliest_buffered_byte`). `0` means nothing has
    /// been evicted (the whole session is buffered locally). Appended last to keep
    /// every prior SSZ union selector stable.
    BacklogFloor(u64),
}

/// Payload for the M9 idempotent RegisterSession handshake.
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct RegisterSessionPayload {
    /// UTF-8 session id bytes.
    pub session_id: Vec<u8>,
    /// 0 on first registration; on reconnect, the highest event_seq the
    /// recorder has confirmed durable. Daemon resumes after this seq.
    pub last_event_seq: u64,
}

/// Payload for the versioned M6 runner registration handshake.
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct RegisterRunnerPayload {
    /// UTF-8 session id bytes.
    pub session_id: Vec<u8>,
    /// Runner protocol version declared by the producer.
    pub runner_protocol_version: u16,
    /// 0 on first registration; on reconnect, the highest event_seq the
    /// recorder has confirmed durable. Daemon resumes after this seq.
    pub last_event_seq: u64,
}

/// Payload for the M9 sequence-numbered SessionEvent. `seq` is the
/// recorder-assigned monotonic counter; `event_bytes` is the SSZ-encoded
/// `SessionEvent`. We carry the event as bytes (not the typed
/// `SessionEvent`) because nesting two SSZ unions across crates triggered
/// a derive ordering mismatch between `ah-core` and `ah-rest-api-contract`;
/// length-prefixed bytes inside the outer envelope avoid that without
/// changing the recorder-wire contract for non-resumable producers.
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct SessionEventSeqPayload {
    pub seq: u64,
    pub event_bytes: Vec<u8>,
}

impl SessionEventSeqPayload {
    /// Wrap a typed `SessionEvent` with a sequence number.
    pub fn new(seq: u64, event: &SessionEvent) -> Self {
        Self {
            seq,
            event_bytes: event.as_ssz_bytes(),
        }
    }

    /// Decode the inner `SessionEvent`. Returns an SSZ decode error on
    /// failure.
    pub fn decode_event(&self) -> Result<SessionEvent, ssz::DecodeError> {
        <SessionEvent as Decode>::from_ssz_bytes(&self.event_bytes)
    }
}

/// Payload for session file events forwarded to the recorder's fusion buffer.
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct SessionFileEventPayload {
    /// Tool use ID for fusion correlation (empty if not applicable)
    pub tool_use_id: Vec<u8>,
    /// Event kind tag (EVENT_TAG_* from ah-recorder format)
    pub event_kind_tag: u8,
    /// JSON-encoded event payload
    pub payload: Vec<u8>,
    /// Whether this event is expected to have a corresponding snapshot
    pub expects_snapshot: bool,
    /// Sub-agent ID if this event is from a sub-agent (empty if not)
    pub sub_agent_id: Vec<u8>,
}

/// Payload for non-PTY command output chunks.
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct CommandChunkPayload {
    pub execution_id: Vec<u8>,
    pub stream: u8,
    pub data: Vec<u8>,
}

impl TaskManagerMessage {
    /// Convenience helper to SSZ‑encode with a 4‑byte little‑endian length prefix.
    pub fn to_length_prefixed_bytes(&self) -> Vec<u8> {
        let payload = self.as_ssz_bytes();
        let mut framed = (payload.len() as u32).to_le_bytes().to_vec();
        framed.extend_from_slice(&payload);
        framed
    }

    /// Decode a single message from an async reader (expects length‑prefixed SSZ)
    pub async fn read_from<R>(reader: &mut R) -> std::io::Result<Self>
    where
        R: AsyncReadExt + Unpin,
    {
        let mut len_buf = [0u8; 4];
        reader.read_exact(&mut len_buf).await?;
        let len = u32::from_le_bytes(len_buf) as usize;

        let mut buf = vec![0u8; len];
        reader.read_exact(&mut buf).await?;

        <TaskManagerMessage as Decode>::from_ssz_bytes(&buf)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, format!("{:?}", e)))
    }

    /// Write a single length‑prefixed message to an async writer.
    pub async fn write_to<W>(&self, writer: &mut W) -> std::io::Result<()>
    where
        W: AsyncWriteExt + Unpin,
    {
        let framed = self.to_length_prefixed_bytes();
        writer.write_all(&framed).await
    }
}

/// Get the base directory for AH sockets following OS conventions
pub fn socket_dir() -> std::path::PathBuf {
    // Prefer explicit override for tests or custom deployments
    let base_dir = if let Ok(dir) = std::env::var("AH_SOCKET_DIR") {
        std::path::PathBuf::from(dir)
    } else if cfg!(target_os = "linux") {
        // Linux: prefer XDG_RUNTIME_DIR, fallback to /tmp
        std::env::var("XDG_RUNTIME_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|_| std::path::PathBuf::from("/tmp"))
            .join("ah")
    } else if cfg!(target_os = "macos") {
        // macOS: use TMPDIR
        std::env::var("TMPDIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|_| std::path::PathBuf::from("/tmp"))
            .join("ah")
    } else if cfg!(windows) {
        // Windows: keep a temp base for generated IPC identifiers.
        std::env::temp_dir().join("ah")
    } else {
        // Other Unix-like systems: /tmp
        std::path::PathBuf::from("/tmp").join("ah")
    };

    ensure_socket_dir(&base_dir);

    base_dir
}

#[cfg(unix)]
const PORTABLE_UNIX_SOCKET_PATH_LIMIT: usize = 100;

/// Build a Unix-domain-socket path for `file_name` that fits the conservative
/// cross-platform socket path budget.
///
/// `AH_SOCKET_DIR` and platform runtime dirs are still preferred when the final
/// path fits. When they are too deep, the socket is relocated to a short
/// per-user/per-base fallback under `/tmp` so tests and nested daemons can bind
/// sockets even when their checkout or harness temp roots are long.
pub fn portable_socket_path(file_name: &str) -> std::path::PathBuf {
    let base_dir = socket_dir();

    #[cfg(unix)]
    {
        let candidate = base_dir.join(file_name);
        if unix_socket_path_len(&candidate) < PORTABLE_UNIX_SOCKET_PATH_LIMIT {
            return candidate;
        }

        let fallback_dir = short_socket_dir_for_base(&base_dir);
        ensure_socket_dir(&fallback_dir);
        fallback_dir.join(file_name)
    }

    #[cfg(not(unix))]
    {
        base_dir.join(file_name)
    }
}

#[cfg(unix)]
fn unix_socket_path_len(path: &std::path::Path) -> usize {
    use std::os::unix::ffi::OsStrExt;

    path.as_os_str().as_bytes().len()
}

#[cfg(unix)]
fn short_socket_dir_for_base(base_dir: &std::path::Path) -> std::path::PathBuf {
    use std::hash::{Hash, Hasher};

    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    base_dir.hash(&mut hasher);
    let base_hash = hasher.finish();
    let uid = unsafe { libc::geteuid() };
    std::path::PathBuf::from("/tmp").join(format!("ah-uds-{uid}-{base_hash:08x}"))
}

fn ensure_socket_dir(base_dir: &std::path::Path) {
    match std::fs::create_dir_all(base_dir) {
        Err(e) => {
            tracing::warn!(
                "Failed to create socket directory {}: {}",
                base_dir.display(),
                e
            );
        }
        #[cfg(unix)]
        Ok(()) => {
            if let Err(e) = set_owner_only_socket_dir_permissions(base_dir) {
                tracing::warn!(
                    "Failed to secure socket directory {}: {}",
                    base_dir.display(),
                    e
                );
            }
        }
        // On non-unix platforms, the created directory needs no further
        // hardening (there is no POSIX mode/ownership to set).
        #[cfg(not(unix))]
        Ok(()) => {}
    }
}

#[cfg(unix)]
fn set_owner_only_socket_dir_permissions(base_dir: &std::path::Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let metadata = std::fs::metadata(base_dir)?;
    let mut perms = metadata.permissions();
    let current_mode = perms.mode() & 0o777;
    if current_mode != 0o700 {
        perms.set_mode(0o700);
        std::fs::set_permissions(base_dir, perms)?;
    }
    Ok(())
}

/// Path for the shared task manager socket used by recorder ↔ task manager IPC
pub fn task_manager_socket_path() -> std::path::PathBuf {
    #[cfg(windows)]
    {
        // Windows: use named pipes instead of Unix sockets.
        //
        // The default name carries the dev-mode worktree suffix, for the same
        // reason `socket_dir()` below routes through a per-worktree base: a
        // named pipe lives in a MACHINE-GLOBAL namespace, and Windows rejects a
        // second first-instance bind of a name a live process already owns. So
        // two worktrees running tests at once had the second daemon die with
        //
        //   named pipe \\.\pipe\agent-harbor-task-manager is already owned by a
        //   live process ... Access is denied. (os error 5)
        //
        // surfacing as "daemon exited during initialisation before signalling
        // readiness" — the Windows analogue of the shared-tmux-socket
        // cross-fire that `scripts/run-test-suite.sh` exists to prevent, and
        // indistinguishable from a product bug at the call site.
        //
        // `get_worktree_suffix()` returns `None` outside dev mode, so a
        // production daemon keeps the well-known name that clients discover.
        let endpoint = std::env::var("AH_TASK_MANAGER_PIPE").unwrap_or_else(|_| {
            match ah_domain_types::workspace::get_worktree_suffix() {
                Some(suffix) => format!(r"\\.\pipe\agent-harbor-task-manager-{suffix}"),
                None => r"\\.\pipe\agent-harbor-task-manager".to_string(),
            }
        });
        std::path::PathBuf::from(endpoint)
    }
    #[cfg(not(windows))]
    {
        portable_socket_path("task-manager.sock")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    use std::sync::{LazyLock, Mutex};

    static ENV_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

    /// Verifies all TaskManagerMessage variants serialize and deserialize correctly.
    #[tokio::test]
    async fn task_manager_message_round_trip() {
        use tokio::io::duplex;

        let event = SessionEvent::status(
            ah_rest_api_contract::SessionStatus::Running,
            chrono::Utc::now().timestamp_millis() as u64,
        );
        let msg = TaskManagerMessage::SessionEvent(event.clone());

        let (mut a, mut b) = duplex(1024);
        let writer = msg.write_to(&mut a);
        let reader = TaskManagerMessage::read_from(&mut b);

        writer.await.expect("write");
        let decoded = reader.await.expect("read");
        assert_eq!(decoded, msg);

        let inject = TaskManagerMessage::InjectInput(b"hi".to_vec());
        let (mut a, mut b) = duplex(1024);
        inject.write_to(&mut a).await.expect("write inject");
        let decoded = TaskManagerMessage::read_from(&mut b).await.expect("read inject");
        assert_eq!(decoded, inject);

        let pty = TaskManagerMessage::PtyData(b"bytes".to_vec());
        let (mut a, mut b) = duplex(1024);
        pty.write_to(&mut a).await.expect("write pty");
        let decoded = TaskManagerMessage::read_from(&mut b).await.expect("read pty");
        assert_eq!(decoded, pty);

        let resize = TaskManagerMessage::PtyResize((120, 40));
        let (mut a, mut b) = duplex(1024);
        resize.write_to(&mut a).await.expect("write resize");
        let decoded = TaskManagerMessage::read_from(&mut b).await.expect("read resize");
        assert_eq!(decoded, resize);

        let pty_exit = TaskManagerMessage::PtyExit(0);
        let (mut a, mut b) = duplex(1024);
        pty_exit.write_to(&mut a).await.expect("write pty_exit");
        let decoded = TaskManagerMessage::read_from(&mut b).await.expect("read pty_exit");
        assert_eq!(decoded, pty_exit);

        let sig = TaskManagerMessage::Signal(15);
        let (mut a, mut b) = duplex(1024);
        sig.write_to(&mut a).await.expect("write sig");
        let decoded = TaskManagerMessage::read_from(&mut b).await.expect("read sig");
        assert_eq!(decoded, sig);

        let status = TaskManagerMessage::ExitStatus(42);
        let (mut a, mut b) = duplex(1024);
        status.write_to(&mut a).await.expect("write status");
        let decoded = TaskManagerMessage::read_from(&mut b).await.expect("read status");
        assert_eq!(decoded, status);

        // I1 — fresh registration: session id only, last_event_seq = 0.
        let register_fresh = TaskManagerMessage::RegisterSession(RegisterSessionPayload {
            session_id: b"sess-7".to_vec(),
            last_event_seq: 0,
        });
        let (mut a, mut b) = duplex(1024);
        register_fresh.write_to(&mut a).await.expect("write register");
        let decoded = TaskManagerMessage::read_from(&mut b).await.expect("read register");
        assert_eq!(decoded, register_fresh);

        // I1 — resume registration: last_event_seq carries the recorder's
        // last confirmed sequence number.
        let register_resume = TaskManagerMessage::RegisterSession(RegisterSessionPayload {
            session_id: b"sess-7".to_vec(),
            last_event_seq: 42,
        });
        let (mut a, mut b) = duplex(1024);
        register_resume.write_to(&mut a).await.expect("write register resume");
        let decoded = TaskManagerMessage::read_from(&mut b).await.expect("read register resume");
        assert_eq!(decoded, register_resume);

        let versioned_register = TaskManagerMessage::RegisterRunner(RegisterRunnerPayload {
            session_id: b"sess-7".to_vec(),
            runner_protocol_version: RUNNER_PROTOCOL_VERSION_CURRENT,
            last_event_seq: 42,
        });
        let (mut a, mut b) = duplex(1024);
        versioned_register.write_to(&mut a).await.expect("write versioned register");
        let decoded = TaskManagerMessage::read_from(&mut b).await.expect("read versioned register");
        assert_eq!(decoded, versioned_register);
        assert!(runner_protocol_version_supported(
            RUNNER_PROTOCOL_VERSION_MIN_SUPPORTED
        ));
        assert!(!runner_protocol_version_supported(
            RUNNER_PROTOCOL_VERSION_MIN_SUPPORTED - 1
        ));

        // SessionEventSeq round trip — wraps a typed SessionEvent in an
        // explicit sequence number.
        let inner_event = SessionEvent::status(
            ah_rest_api_contract::SessionStatus::Running,
            chrono::Utc::now().timestamp_millis() as u64,
        );
        let seq_event =
            TaskManagerMessage::SessionEventSeq(SessionEventSeqPayload::new(7, &inner_event));
        let (mut a, mut b) = duplex(1024);
        seq_event.write_to(&mut a).await.expect("write seq event");
        let decoded = TaskManagerMessage::read_from(&mut b).await.expect("read seq event");
        assert_eq!(decoded, seq_event);
        if let TaskManagerMessage::SessionEventSeq(payload) = decoded {
            assert_eq!(payload.seq, 7);
            assert_eq!(payload.decode_event().unwrap(), inner_event);
        } else {
            panic!("expected SessionEventSeq");
        }

        // SendPrompt round trip — UTF-8 bytes for an ACP follow-up prompt.
        let send_prompt = TaskManagerMessage::SendPrompt(b"List the files".to_vec());
        let (mut a, mut b) = duplex(1024);
        send_prompt.write_to(&mut a).await.expect("write send_prompt");
        let decoded = TaskManagerMessage::read_from(&mut b).await.expect("read send_prompt");
        assert_eq!(decoded, send_prompt);

        let passthrough_ping = TaskManagerMessage::PassthroughPing(11);
        let (mut a, mut b) = duplex(1024);
        passthrough_ping.write_to(&mut a).await.expect("write passthrough ping");
        let decoded = TaskManagerMessage::read_from(&mut b).await.expect("read passthrough ping");
        assert_eq!(decoded, passthrough_ping);

        let passthrough_pong = TaskManagerMessage::PassthroughPong(11);
        let (mut a, mut b) = duplex(1024);
        passthrough_pong.write_to(&mut a).await.expect("write passthrough pong");
        let decoded = TaskManagerMessage::read_from(&mut b).await.expect("read passthrough pong");
        assert_eq!(decoded, passthrough_pong);

        // Session-Sharing M14: BacklogFloor carries the earliest buffered
        // recording-byte offset advertised to a follower on attach.
        for offset in [0u64, 1, 25, u64::MAX] {
            let floor = TaskManagerMessage::BacklogFloor(offset);
            let (mut a, mut b) = duplex(1024);
            floor.write_to(&mut a).await.expect("write backlog floor");
            let decoded = TaskManagerMessage::read_from(&mut b).await.expect("read backlog floor");
            assert_eq!(decoded, floor);
        }
    }

    #[cfg(unix)]
    #[test]
    fn socket_dir_tightens_existing_directory_permissions() {
        let _guard = ENV_LOCK.lock().expect("env lock");
        let prior = std::env::var_os("AH_SOCKET_DIR");
        let tmp = tempfile::tempdir().expect("tempdir");
        let socket_base = tmp.path().join("preexisting-socket-dir");
        std::fs::create_dir(&socket_base).expect("create socket dir");
        std::fs::set_permissions(&socket_base, std::fs::Permissions::from_mode(0o777))
            .expect("make socket dir insecure");

        std::env::set_var("AH_SOCKET_DIR", &socket_base);
        let resolved = socket_dir();

        match prior {
            Some(value) => std::env::set_var("AH_SOCKET_DIR", value),
            None => std::env::remove_var("AH_SOCKET_DIR"),
        }

        assert_eq!(resolved, socket_base);
        let mode =
            std::fs::metadata(&resolved).expect("socket dir metadata").permissions().mode() & 0o777;
        assert_eq!(
            mode, 0o700,
            "existing socket directory must be owner-only, got {mode:o}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn portable_socket_path_preserves_short_socket_dir() {
        let _guard = ENV_LOCK.lock().expect("env lock");
        let prior = std::env::var_os("AH_SOCKET_DIR");
        let socket_base = std::path::PathBuf::from("/tmp").join(format!(
            "ah-wire-short-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let _ = std::fs::remove_dir_all(&socket_base);

        std::env::set_var("AH_SOCKET_DIR", &socket_base);
        let path = portable_socket_path("tm.sock");

        match prior {
            Some(value) => std::env::set_var("AH_SOCKET_DIR", value),
            None => std::env::remove_var("AH_SOCKET_DIR"),
        }
        let _ = std::fs::remove_dir_all(&socket_base);

        assert_eq!(path, socket_base.join("tm.sock"));
    }

    #[cfg(unix)]
    #[test]
    fn portable_socket_path_relocates_long_socket_dir() {
        let _guard = ENV_LOCK.lock().expect("env lock");
        let prior = std::env::var_os("AH_SOCKET_DIR");
        let tmp = tempfile::tempdir().expect("tempdir");
        let long_component = "deep-socket-root-".repeat(8);
        let socket_base = tmp.path().join(long_component).join("sockets");
        std::fs::create_dir_all(&socket_base).expect("create long socket base");

        std::env::set_var("AH_SOCKET_DIR", &socket_base);
        let path = portable_socket_path("task-manager.sock");

        match prior {
            Some(value) => std::env::set_var("AH_SOCKET_DIR", value),
            None => std::env::remove_var("AH_SOCKET_DIR"),
        }

        assert!(
            !path.starts_with(&socket_base),
            "long socket dir should relocate to short fallback: {}",
            path.display()
        );
        assert!(
            unix_socket_path_len(&path) < PORTABLE_UNIX_SOCKET_PATH_LIMIT,
            "fallback socket path should fit portable budget: {}",
            path.display()
        );
        assert_eq!(
            path.file_name().and_then(|name| name.to_str()),
            Some("task-manager.sock")
        );
        let parent = path.parent().expect("fallback parent");
        let mode = std::fs::metadata(parent)
            .expect("fallback parent metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(
            mode, 0o700,
            "fallback socket directory must be owner-only, got {mode:o}"
        );
    }

    /// Production keeps the well-known pipe name, because that is the name
    /// clients discover. Only dev mode adds the worktree suffix.
    #[cfg(windows)]
    #[test]
    fn task_manager_socket_path_uses_windows_default_pipe() {
        let _guard = ENV_LOCK.lock().expect("env lock");
        std::env::remove_var("AH_TASK_MANAGER_PIPE");
        std::env::remove_var("AH_DEV_MODE");
        let path = task_manager_socket_path();
        assert_eq!(
            path.to_string_lossy(),
            r"\\.\pipe\agent-harbor-task-manager"
        );
    }

    /// Regression: a named pipe lives in a MACHINE-GLOBAL namespace, so two
    /// worktrees running tests concurrently fought over one name and the second
    /// daemon died with `already owned by a live process ... Access is denied`,
    /// surfacing as "daemon exited during initialisation before signalling
    /// readiness". In dev mode the name must therefore carry the worktree
    /// suffix, exactly as `socket_dir()` isolates the unix socket directory.
    ///
    /// Meaningful on unix too: the assertion is that the dev-mode path differs
    /// from the production one and is worktree-derived, which the old
    /// unconditional constant fails on any platform.
    #[cfg(windows)]
    #[test]
    fn task_manager_pipe_is_worktree_isolated_in_dev_mode() {
        let _guard = ENV_LOCK.lock().expect("env lock");
        std::env::remove_var("AH_TASK_MANAGER_PIPE");
        std::env::set_var("AH_DEV_MODE", "1");

        let path = task_manager_socket_path();
        let rendered = path.to_string_lossy().into_owned();
        // Read the suffix while AH_DEV_MODE is still set — `get_worktree_suffix`
        // returns `None` without it, which would make the check below vacuous.
        let suffix = ah_domain_types::workspace::get_worktree_suffix();

        std::env::remove_var("AH_DEV_MODE");

        // Only assert isolation when this checkout actually resolves a worktree
        // identifier; otherwise `get_worktree_suffix()` legitimately returns
        // `None` and the production name is correct.
        if let Some(suffix) = suffix {
            assert_eq!(
                rendered,
                format!(r"\\.\pipe\agent-harbor-task-manager-{suffix}"),
                "dev-mode pipe must be worktree-scoped so two checkouts cannot \
                 collide in the global pipe namespace"
            );
            assert_ne!(
                rendered, r"\\.\pipe\agent-harbor-task-manager",
                "dev-mode pipe must not reuse the production name"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn task_manager_socket_path_honors_windows_override() {
        let _guard = ENV_LOCK.lock().expect("env lock");
        std::env::set_var("AH_TASK_MANAGER_PIPE", r"\\.\pipe\ah-custom-pipe");
        let path = task_manager_socket_path();
        std::env::remove_var("AH_TASK_MANAGER_PIPE");
        assert_eq!(path.to_string_lossy(), r"\\.\pipe\ah-custom-pipe");
    }
}
