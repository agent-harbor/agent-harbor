// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **recorder control endpoint**: how `ah agent pty-snapshot|send-keys|
//! kill|list-background`, running in an `ah` process of their own, reach the
//! [`BackgroundProcessManager`](crate::BackgroundProcessManager) that owns a
//! session's taken-over commands.
//!
//! # Why a socket, and why a discoverable one
//!
//! A taken-over command is owned by the **recorder** process
//! (`ah agent record`), in memory: its containment handle, its terminal and
//! its auto-termination deadline are all fields of the recorder's manager.
//! The commands the `[AH-ANTI-HALT]` block tells the agent to run are
//! ordinary `ah` invocations with no access to any of that, so the block's
//! promise is only kept if the recorder answers them.
//!
//! Every other local endpoint in Agent Harbor is handed to its peer as a
//! path in the environment, because the peer is the process the host
//! launched. This one cannot be: the peer is whatever `ah` the agent (or a
//! human in another terminal) runs later, and the only thing it is given is
//! the **command id** the block printed. So the socket's path is derived from
//! the session instead of generated:
//!
//! ```text
//! ~/.agent-harbor/run/background/<session_id>.sock
//! ```
//!
//! and a client resolves the session from `AH_SESSION_ID` — which every
//! process of a session inherits — or, failing that, by asking each session
//! in the directory whether it knows the id.
//!
//! # What it is scoped to, and what it checks
//!
//! Like the drain endpoint (`ah_cli::notification_drain`), everything the
//! endpoint acts on is fixed when it is bound: the **session** is the one the
//! recorder is recording, and a request cannot name another. A request
//! carries only the protocol version and one operation on one background
//! process **of that session**; `deny_unknown_fields` refuses any key that
//! would try to name a session, a pid or a path.
//!
//! The directory is created `0700` and the socket is bound inside it, so the
//! socket is reachable only by its owner. That is the boundary: a process
//! running as the same user already holds the user's own authority (it can
//! debug the recorder itself), exactly as `ah_core::recorder_control`
//! describes for the recorder's other sockets. What the endpoint does add is
//! a **peer check** — the connecting process's effective uid must be the
//! endpoint's own — so a socket that somehow ends up reachable by another
//! account (an inherited descriptor, a misconfigured mount) still serves
//! nobody else. The client checks the other direction: it refuses to speak to
//! a socket whose directory it does not own, or that is group- or
//! world-writable, so a directory an attacker can write cannot be used to
//! plant an endpoint that answers in the recorder's place.
//!
//! # Bounds
//!
//! One request per connection, at most [`MAX_REQUEST_BYTES`] of it, read
//! within [`READ_DEADLINE`], and at most [`MAX_CONNECTIONS`] connections held
//! at once. A peer that connects and says nothing therefore costs one thread
//! for one deadline, and no peer can make the recorder hold descriptors
//! without bound.

#![cfg(unix)]

use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::keys::KeySequence;

/// The wire version. A client and a recorder of different versions refuse
/// each other rather than guessing.
pub const PROTOCOL_VERSION: u32 = 1;

/// The most bytes one request line may be.
pub const MAX_REQUEST_BYTES: u64 = 64 * 1024;

/// How long a connected peer has to send its line.
pub const READ_DEADLINE: Duration = Duration::from_secs(5);

/// How long a client waits for the recorder's answer. Generous because the
/// answer may wait on the recorder's monitor task finishing a diagnosis tick.
pub const CLIENT_DEADLINE: Duration = Duration::from_secs(20);

/// The most connections the endpoint holds at once.
pub const MAX_CONNECTIONS: usize = 16;

/// How long the accept loop waits on the socket before re-reading its stop
/// flag — so dropping the endpoint is noticed promptly without the loop
/// spinning while nothing connects.
const ACCEPT_POLL_TIMEOUT_MS: libc::c_int = 250;

/// One operation on a session's background processes.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ControlOp {
    /// Every background process of this session (`ah agent list-background`).
    ///
    /// Spelled as an empty struct variant rather than a unit one because
    /// serde admits any key beside the tag of a unit variant, which would let
    /// a request carry a session, a database or a pid past
    /// `deny_unknown_fields`.
    ListBackground {},
    /// The current screen of one of them (`ah agent pty-snapshot`).
    PtySnapshot {
        /// The command id the `[AH-ANTI-HALT]` block printed, or a unique
        /// prefix of it.
        id: String,
        /// The most lines of screen to return.
        max_lines: usize,
    },
    /// Write keystrokes to one of them (`ah agent send-keys`).
    SendKeys {
        /// The command id, or a unique prefix of it.
        id: String,
        /// What to type, rendered by the CLI from its flags.
        keys: KeySequence,
    },
    /// Terminate one of them and its tree (`ah agent kill`).
    Kill {
        /// The command id, or a unique prefix of it.
        id: String,
    },
}

/// A request: the version and one operation, and nothing else.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ControlRequest {
    /// [`PROTOCOL_VERSION`].
    pub version: u32,
    /// What to do.
    pub op: ControlOp,
}

impl ControlRequest {
    /// A request carrying `op` at this build's protocol version.
    #[must_use]
    pub fn new(op: ControlOp) -> Self {
        Self {
            version: PROTOCOL_VERSION,
            op,
        }
    }
}

/// One background process as the endpoint describes it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BackgroundEntry {
    /// The command id the `[AH-ANTI-HALT]` block printed — what every one of
    /// these commands takes.
    pub id: String,
    /// The command line, as the monitor described it.
    pub command: String,
    /// The root pid of its tree.
    pub pid: u32,
    /// Whether it is taken over (Agent Harbor owns its tree and can drive its
    /// terminal) rather than merely registered.
    pub taken_over: bool,
    /// Whether it has an interactive terminal to snapshot and type into.
    pub has_terminal: bool,
    /// How long it has been in the background, in seconds.
    pub age_secs: u64,
    /// How long until it is auto-terminated without interaction, in seconds.
    pub auto_terminate_in_secs: u64,
    /// Its status, as the manager tracks it.
    pub status: String,
}

/// What an operation produced.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ControlAnswer {
    /// Every background process of the session, newest last.
    Background {
        /// The session the answering recorder is recording.
        session_id: String,
        /// Its background processes.
        processes: Vec<BackgroundEntry>,
    },
    /// A process's current screen.
    Snapshot {
        /// The id resolved from the request's (possibly abbreviated) one.
        id: String,
        /// The screen's lines, top to bottom.
        lines: Vec<String>,
        /// Total bytes the process has written.
        total_bytes: u64,
    },
    /// Keystrokes were written.
    KeysSent {
        /// The id resolved from the request's.
        id: String,
        /// How many bytes reached the process.
        bytes: usize,
    },
    /// A process was terminated.
    Killed {
        /// The id resolved from the request's.
        id: String,
        /// Pids still alive after the termination sequence (empty on
        /// success); reported rather than hidden.
        survivors: Vec<u32>,
    },
    /// The operation was refused. The message is for a human (and for the
    /// agent reading the command's output), never a reason to retry.
    Refused {
        /// Why.
        message: String,
    },
}

/// A response: the version and one answer.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ControlResponse {
    /// [`PROTOCOL_VERSION`].
    pub version: u32,
    /// What happened.
    pub answer: ControlAnswer,
}

impl ControlResponse {
    /// A response carrying `answer`.
    #[must_use]
    pub fn new(answer: ControlAnswer) -> Self {
        Self {
            version: PROTOCOL_VERSION,
            answer,
        }
    }

    /// A refusal with `message`.
    #[must_use]
    pub fn refused(message: impl Into<String>) -> Self {
        Self::new(ControlAnswer::Refused {
            message: message.into(),
        })
    }
}

/// What the endpoint does with a request: the recorder implements this by
/// asking its monitor task, which owns the manager.
pub trait BackgroundControl: Send + Sync + 'static {
    /// Answer one operation. Infallible by design: a refusal is an answer,
    /// because the caller has to learn why it was not served.
    fn answer(&self, op: ControlOp) -> ControlAnswer;
}

/// The directory holding every recorder's control socket.
#[must_use]
pub fn control_dir() -> Option<PathBuf> {
    Some(ah_domain_types::ah_run_dir()?.join("background"))
}

/// The socket path of `session_id`, or `None` when the session id cannot name
/// a file or there is no run directory.
#[must_use]
pub fn socket_path(session_id: &str) -> Option<PathBuf> {
    socket_path_in(&control_dir()?, session_id)
}

/// [`socket_path`] in an explicit directory.
#[must_use]
pub fn socket_path_in(dir: &Path, session_id: &str) -> Option<PathBuf> {
    if session_id.is_empty()
        || session_id.len() > 128
        || session_id.starts_with('.')
        || !session_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
    {
        return None;
    }
    Some(dir.join(format!("{session_id}.sock")))
}

/// Every session with a control socket in `dir`, by session id.
///
/// Used by a client that was given a command id and no session: it asks each
/// in turn. Sorted, so the order is stable.
#[must_use]
pub fn sessions_in(dir: &Path) -> Vec<(String, PathBuf)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut sessions: Vec<(String, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let session = path.file_stem()?.to_str()?.to_owned();
            (path.extension()? == "sock").then_some((session, path))
        })
        .collect();
    sessions.sort();
    sessions
}

/// Every session with a control socket in the default directory.
#[must_use]
pub fn sessions() -> Vec<(String, PathBuf)> {
    control_dir().as_deref().map(sessions_in).unwrap_or_default()
}

/// A bound, serving control endpoint. Dropping it stops serving and removes
/// the socket, so a session that has ended leaves none behind.
#[must_use = "dropping the endpoint closes the session's control socket"]
pub struct ControlEndpoint {
    path: PathBuf,
    stopping: Arc<AtomicBool>,
    accept: Option<std::thread::JoinHandle<()>>,
}

impl std::fmt::Debug for ControlEndpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ControlEndpoint")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl ControlEndpoint {
    /// Bind the control socket of `session_id` in the default directory and
    /// serve `handler` on it.
    ///
    /// A stale socket from a recorder that was killed is replaced: it answers
    /// nobody, and the only process that may be bound there is this user's.
    ///
    /// # Errors
    ///
    /// When the run directory cannot be resolved or created, the session id
    /// cannot name a socket, or the socket cannot be bound.
    pub fn bind(session_id: &str, handler: Arc<dyn BackgroundControl>) -> std::io::Result<Self> {
        let dir = control_dir().ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "no agent-harbor run directory to bind the background control socket in",
            )
        })?;
        Self::bind_in(&dir, session_id, handler)
    }

    /// [`Self::bind`] in an explicit directory (tests, and a caller that
    /// resolved the run directory itself).
    ///
    /// # Errors
    ///
    /// See [`Self::bind`].
    pub fn bind_in(
        dir: &Path,
        session_id: &str,
        handler: Arc<dyn BackgroundControl>,
    ) -> std::io::Result<Self> {
        let path = socket_path_in(dir, session_id).ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("{session_id:?} is not a usable session id for a control socket"),
            )
        })?;
        std::fs::create_dir_all(dir)?;
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        }
        // A socket left by a recorder that died answers nobody; the new one
        // takes its place. Only this user can have put it there (0700 above).
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path)?;
        listener.set_nonblocking(true)?;
        let stopping = Arc::new(AtomicBool::new(false));
        let accept = {
            let stopping = Arc::clone(&stopping);
            let handler = Arc::clone(&handler);
            std::thread::Builder::new()
                .name("ah-background-control".into())
                .spawn(move || serve(&listener, &stopping, &handler))?
        };
        tracing::info!(
            component = "ah-background-proc",
            operation = "control_endpoint",
            session_id,
            socket = %path.display(),
            "the session's background processes can be driven with `ah agent \
             pty-snapshot|send-keys|kill|list-background`"
        );
        Ok(Self {
            path,
            stopping,
            accept: Some(accept),
        })
    }

    /// The socket a client connects to.
    #[must_use]
    pub fn socket_path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ControlEndpoint {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::SeqCst);
        // The accept loop polls the flag between accepts; removing the socket
        // makes a late client fail fast rather than hang.
        let _ = std::fs::remove_file(&self.path);
        if let Some(accept) = self.accept.take() {
            let _ = accept.join();
        }
    }
}

/// Accept and answer connections until the endpoint is dropped.
fn serve(listener: &UnixListener, stopping: &AtomicBool, handler: &Arc<dyn BackgroundControl>) {
    let in_flight = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    while !stopping.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, _)) => {
                if in_flight.load(Ordering::SeqCst) >= MAX_CONNECTIONS {
                    // At the cap, a peer is dropped rather than queued: these
                    // are interactive, one-shot commands, so a client that
                    // finds the endpoint busy is better off being told at
                    // once than waiting behind a flood.
                    tracing::warn!(
                        component = "ah-background-proc",
                        operation = "control_endpoint",
                        "refusing a control connection: the endpoint is at its connection limit"
                    );
                    drop(stream);
                    continue;
                }
                in_flight.fetch_add(1, Ordering::SeqCst);
                let handler = Arc::clone(handler);
                let held = Arc::clone(&in_flight);
                let spawned = std::thread::Builder::new()
                    .name("ah-background-control-conn".into())
                    .spawn(move || {
                        answer_connection(stream, &handler);
                        held.fetch_sub(1, Ordering::SeqCst);
                    });
                if spawned.is_err() {
                    in_flight.fetch_sub(1, Ordering::SeqCst);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                // Wait on the socket rather than spinning: an idle recorder
                // wakes this thread only when a client connects, and the
                // timeout is only how long `Drop` waits to be noticed.
                let mut poll = libc::pollfd {
                    fd: listener.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                // SAFETY: one live pollfd, owned by this thread's listener.
                unsafe { libc::poll(&mut poll, 1, ACCEPT_POLL_TIMEOUT_MS) };
            }
            Err(_) => return,
        }
    }
}

/// Read one request, answer it, close.
fn answer_connection(stream: UnixStream, handler: &Arc<dyn BackgroundControl>) {
    let response = match read_request(&stream) {
        Ok(request) if request.version != PROTOCOL_VERSION => ControlResponse::refused(format!(
            "this recorder speaks background-control protocol {PROTOCOL_VERSION}, the request \
             is version {}",
            request.version
        )),
        Ok(request) => ControlResponse::new(handler.answer(request.op)),
        Err(message) => ControlResponse::refused(message),
    };
    let mut stream = stream;
    if let Ok(mut line) = serde_json::to_vec(&response) {
        line.push(b'\n');
        let _ = stream.write_all(&line);
        let _ = stream.flush();
    }
}

/// Read and validate one request line, checking the peer first.
fn read_request(stream: &UnixStream) -> Result<ControlRequest, String> {
    let peer =
        peer_uid(stream).ok_or_else(|| "the peer's identity could not be read".to_string())?;
    // SAFETY: `geteuid` has no preconditions and cannot fail.
    let own = unsafe { libc::geteuid() };
    if peer != own {
        return Err("the background control endpoint serves only its own user".to_string());
    }
    let _ = stream.set_read_timeout(Some(READ_DEADLINE));
    let mut reader = BufReader::new(stream.take(MAX_REQUEST_BYTES));
    let mut line = String::new();
    reader
        .read_line(&mut line)
        .map_err(|error| format!("the request could not be read: {error}"))?;
    serde_json::from_str(line.trim_end())
        .map_err(|error| format!("the request is not a background-control request: {error}"))
}

/// The connecting process's effective uid.
fn peer_uid(stream: &UnixStream) -> Option<u32> {
    #[cfg(target_os = "linux")]
    {
        let mut credentials: libc::ucred = unsafe { std::mem::zeroed() };
        let mut length = u32::try_from(std::mem::size_of::<libc::ucred>()).ok()?;
        // SAFETY: an owned socket; the buffer is valid for `length` bytes,
        // which the kernel updates to what it wrote.
        let read = unsafe {
            libc::getsockopt(
                stream.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&mut credentials as *mut libc::ucred).cast(),
                &mut length,
            )
        };
        (read == 0).then_some(credentials.uid)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let mut uid: libc::uid_t = 0;
        let mut gid: libc::gid_t = 0;
        // SAFETY: an owned socket and two valid out-pointers.
        let read = unsafe { libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) };
        (read == 0).then_some(uid)
    }
}

/// Why a client could not get an answer.
#[derive(Debug, thiserror::Error)]
pub enum ControlClientError {
    /// No recorder is listening there (none ever was, or it has ended).
    #[error("no Agent Harbor recorder is listening on {0}")]
    NotListening(PathBuf),
    /// The socket's directory is not one this user owns privately, so an
    /// endpoint in it cannot be trusted to be the recorder's.
    #[error("{0} is not a private directory of this user; refusing to speak to a socket in it")]
    Untrusted(PathBuf),
    /// The connection or the exchange failed.
    #[error("the background control exchange failed: {0}")]
    Io(#[from] std::io::Error),
    /// The answer was not a background-control response.
    #[error("the recorder's answer could not be read: {0}")]
    Malformed(String),
}

/// Ask the recorder at `socket` to perform `op`.
///
/// # Errors
///
/// [`ControlClientError`]: nothing was done.
pub fn request(socket: &Path, op: ControlOp) -> Result<ControlAnswer, ControlClientError> {
    let dir = socket.parent().unwrap_or(Path::new("/"));
    if !is_private_directory(dir) {
        return Err(ControlClientError::Untrusted(dir.to_path_buf()));
    }
    let stream = match UnixStream::connect(socket) {
        Ok(stream) => stream,
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
            ) =>
        {
            return Err(ControlClientError::NotListening(socket.to_path_buf()));
        }
        Err(error) => return Err(ControlClientError::Io(error)),
    };
    stream.set_read_timeout(Some(CLIENT_DEADLINE))?;
    stream.set_write_timeout(Some(CLIENT_DEADLINE))?;
    let mut line = serde_json::to_vec(&ControlRequest::new(op))
        .map_err(|error| ControlClientError::Malformed(error.to_string()))?;
    line.push(b'\n');
    {
        let mut writer = &stream;
        writer.write_all(&line)?;
        writer.flush()?;
    }
    let mut answer = String::new();
    BufReader::new((&stream).take(MAX_REQUEST_BYTES)).read_line(&mut answer)?;
    let response: ControlResponse = serde_json::from_str(answer.trim_end())
        .map_err(|error| ControlClientError::Malformed(error.to_string()))?;
    if response.version != PROTOCOL_VERSION {
        return Err(ControlClientError::Malformed(format!(
            "the recorder speaks background-control protocol {}, this build speaks \
             {PROTOCOL_VERSION}",
            response.version
        )));
    }
    Ok(response.answer)
}

/// Whether `dir` is a directory this user owns and nobody else may write to.
///
/// A socket in a directory someone else can write to is a socket someone else
/// can replace, so a client refuses it rather than handing it a session id
/// and keystrokes.
fn is_private_directory(dir: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    use std::os::unix::fs::PermissionsExt;

    let Ok(metadata) = std::fs::metadata(dir) else {
        return false;
    };
    // SAFETY: `geteuid` has no preconditions and cannot fail.
    let own = unsafe { libc::geteuid() };
    metadata.is_dir() && metadata.uid() == own && metadata.permissions().mode() & 0o022 == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SpecialKey;

    /// A handler that records what it was asked and answers fixed values.
    struct Recorded {
        seen: std::sync::Mutex<Vec<ControlOp>>,
    }

    impl BackgroundControl for Recorded {
        fn answer(&self, op: ControlOp) -> ControlAnswer {
            self.seen.lock().unwrap_or_else(|poison| poison.into_inner()).push(op.clone());
            match op {
                ControlOp::ListBackground {} => ControlAnswer::Background {
                    session_id: "ses_control".to_string(),
                    processes: Vec::new(),
                },
                ControlOp::PtySnapshot { id, .. } => ControlAnswer::Snapshot {
                    id,
                    lines: vec!["Proceed? [y/N] ".to_string()],
                    total_bytes: 15,
                },
                ControlOp::SendKeys { id, keys } => ControlAnswer::KeysSent {
                    id,
                    bytes: keys.to_bytes().len(),
                },
                ControlOp::Kill { id } => ControlAnswer::Killed {
                    id,
                    survivors: Vec::new(),
                },
            }
        }
    }

    /// The whole round trip over a real socket: every operation reaches the
    /// handler as it was sent, and its answer comes back.
    #[test]
    fn every_operation_round_trips_over_the_socket() {
        let dir = tempfile::tempdir().expect("scratch");
        let handler = Arc::new(Recorded {
            seen: std::sync::Mutex::new(Vec::new()),
        });
        let endpoint =
            ControlEndpoint::bind_in(dir.path(), "ses_control", handler.clone()).expect("bind");
        let socket = endpoint.socket_path().to_path_buf();

        let keys = KeySequence::from_text("y").key(SpecialKey::Enter);
        let answers: Vec<ControlAnswer> = [
            ControlOp::ListBackground {},
            ControlOp::PtySnapshot {
                id: "cmd-abc".to_string(),
                max_lines: 24,
            },
            ControlOp::SendKeys {
                id: "cmd-abc".to_string(),
                keys: keys.clone(),
            },
            ControlOp::Kill {
                id: "cmd-abc".to_string(),
            },
        ]
        .into_iter()
        .map(|op| request(&socket, op).expect("the recorder answers"))
        .collect();

        assert!(matches!(
            answers.first(),
            Some(ControlAnswer::Background { session_id, .. }) if session_id == "ses_control"
        ));
        assert!(matches!(
            answers.get(1),
            Some(ControlAnswer::Snapshot { lines, .. }) if lines == &["Proceed? [y/N] ".to_string()]
        ));
        assert!(matches!(
            answers.get(2),
            Some(ControlAnswer::KeysSent { bytes, .. }) if *bytes == keys.to_bytes().len()
        ));
        assert!(matches!(answers.get(3), Some(ControlAnswer::Killed { .. })));

        let seen = handler.seen.lock().unwrap_or_else(|poison| poison.into_inner()).clone();
        assert_eq!(seen.len(), 4, "every request reached the handler");
        assert_eq!(
            seen.get(2),
            Some(&ControlOp::SendKeys {
                id: "cmd-abc".to_string(),
                keys
            }),
            "the key sequence crosses the wire unchanged"
        );
    }

    /// A request may not name a session, a pid or a path: the endpoint's
    /// scope is fixed when it is bound.
    #[test]
    fn a_request_naming_anything_outside_its_scope_is_refused() {
        for line in [
            // A key beside the operation.
            r#"{"version":1,"op":{"kind":"list_background"},"session_id":"ses_other"}"#,
            // A key inside it.
            r#"{"version":1,"op":{"kind":"kill","id":"cmd-a","pid":4242}}"#,
            r#"{"version":1,"op":{"kind":"list_background","database":"/tmp/x.sqlite"}}"#,
        ] {
            let parsed: Result<ControlRequest, _> = serde_json::from_str(line);
            assert!(
                parsed.is_err(),
                "an unknown key is refused: {line} -> {parsed:?}"
            );
        }
        // The shape a client actually sends round-trips.
        let request = ControlRequest::new(ControlOp::ListBackground {});
        let wire = serde_json::to_string(&request).expect("serialize");
        assert_eq!(wire, r#"{"version":1,"op":{"kind":"list_background"}}"#);
        assert_eq!(
            serde_json::from_str::<ControlRequest>(&wire).expect("round trip"),
            request
        );
    }

    /// A socket whose directory is world- or group-writable is not spoken to.
    #[test]
    fn a_socket_in_a_writable_directory_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("scratch");
        let handler = Arc::new(Recorded {
            seen: std::sync::Mutex::new(Vec::new()),
        });
        let endpoint = ControlEndpoint::bind_in(dir.path(), "ses_open", handler).expect("bind");
        let socket = endpoint.socket_path().to_path_buf();
        assert!(request(&socket, ControlOp::ListBackground {}).is_ok());
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o777))
            .expect("widen the directory");
        let refused = request(&socket, ControlOp::ListBackground {});
        assert!(
            matches!(refused, Err(ControlClientError::Untrusted(_))),
            "a writable directory is refused: {refused:?}"
        );
    }

    /// A session with no recorder answers "not listening" rather than
    /// hanging, and the endpoint's socket is gone once it is dropped.
    #[test]
    fn a_session_with_no_recorder_is_not_listening() {
        let dir = tempfile::tempdir().expect("scratch");
        let socket = socket_path_in(dir.path(), "ses_absent").expect("path");
        assert!(matches!(
            request(&socket, ControlOp::ListBackground {}),
            Err(ControlClientError::NotListening(_))
        ));

        let handler = Arc::new(Recorded {
            seen: std::sync::Mutex::new(Vec::new()),
        });
        let endpoint = ControlEndpoint::bind_in(dir.path(), "ses_gone", handler).expect("bind");
        let path = endpoint.socket_path().to_path_buf();
        assert_eq!(
            sessions_in(dir.path()),
            vec![("ses_gone".to_string(), path.clone())]
        );
        drop(endpoint);
        assert!(!path.exists(), "a dropped endpoint leaves no socket behind");
        assert!(sessions_in(dir.path()).is_empty());
    }

    #[test]
    fn a_session_id_that_is_not_a_plain_identifier_names_no_socket() {
        let dir = Path::new("/run/background");
        assert!(socket_path_in(dir, "ses_abc-1.2").is_some());
        for bad in ["", "../escape", "a/b", ".hidden"] {
            assert!(socket_path_in(dir, bad).is_none(), "{bad}");
        }
    }
}
