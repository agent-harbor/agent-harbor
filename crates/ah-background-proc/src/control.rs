// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **recorder control endpoint**: how `ah agent pty-snapshot|send-keys|
//! kill|list-background|ask-user` (and the REST service's actions on a
//! command with a person: its keys, kill, hand-back and PTY stream), running
//! in a process of their own, reach the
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
//! <state base>/run/background/<session_id>.sock
//! ```
//!
//! where `<state base>` is [`ah_domain_types::ah_state_base_dir`]'s —
//! `~/Library/Application Support/agent-harbor` on macOS,
//! `${XDG_STATE_HOME:-~/.local/state}/agent-harbor` on Linux,
//! `%LOCALAPPDATA%\agent-harbor` on Windows, or `AH_HOME` when it is set.
//!
//! A client resolves the session from `AH_SESSION_ID` — which every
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
//! within [`READ_DEADLINE`], at most [`MAX_CONNECTIONS`] one-line requests
//! and at most [`MAX_TERMINAL_WATCHES`] terminal watches held at once. A peer
//! that connects and says nothing therefore costs one thread for one
//! deadline, and no peer can make the recorder hold descriptors without
//! bound.
//!
//! Every request is answered with one line and the connection closes, except
//! a terminal watch ([`ControlOp::WatchTerminal`]): after its first line, the
//! connection carries the command's output ([`WatchFrame`]) until the
//! command's terminal closes or the watcher goes away. It writes a keep-alive
//! line after [`WATCH_KEEP_ALIVE`] without output, so a watcher that left is
//! noticed by the failed write and its connection let go.
//!
//! The two are counted apart, because the inbox card's own keys, kill and
//! hand-back come through this endpoint too, and watching a terminal must
//! never stop the person typing into it. A connection takes one of the
//! [`MAX_CONNECTIONS`] when it is accepted (a peer over that is closed at
//! the door, unanswered); once its request is read and is a watch, it takes
//! one of the [`MAX_TERMINAL_WATCHES`] and gives the first back, so a watch
//! costs a one-line slot only while its request is read. A watch over its
//! limit is answered [`ControlAnswer::TooManyWatchers`] at once, never queued.
//! Each slot is a `Slot` guard, released when it drops, so every way a
//! connection ends gives back exactly what it took.

#![cfg(unix)]

use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::handover::{HandoverItem, HandoverRefusal};
use crate::keys::{KeySequence, PersonKeys};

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

/// The most one-line requests the endpoint serves at once (every
/// operation's but a watch's, and a watch's while its request is read).
pub const MAX_CONNECTIONS: usize = 16;

/// The most terminal watches ([`ControlOp::WatchTerminal`]) the endpoint
/// serves at once, counted apart from [`MAX_CONNECTIONS`]: open watches never
/// take the capacity the person's keys, kill and hand-back need.
pub const MAX_TERMINAL_WATCHES: usize = 16;

/// How long a terminal watch goes without output before it writes a
/// keep-alive line ([`WatchFrame::KeepAlive`]).
pub const WATCH_KEEP_ALIVE: Duration = Duration::from_secs(5);

/// How long a watch's write may block on a watcher that does not read
/// before the watch is let go.
const WATCH_WRITE_DEADLINE: Duration = Duration::from_secs(10);

/// How long a watching client waits for its next line: well past the
/// keep-alive, so a silent recorder is noticed and a quiet command is not.
const WATCH_READ_DEADLINE: Duration = Duration::from_secs(30);

/// The longest line of a watch: its first line carries the whole screen.
const MAX_WATCH_LINE_BYTES: u64 = 4 * 1024 * 1024;

/// The accept loop's `poll` timeout: none. It sleeps until a client connects
/// or the endpoint is dropped, which closes the wake descriptor it also
/// watches. An idle recorder's accept thread is therefore never scheduled.
const ACCEPT_POLL_TIMEOUT_MS: libc::c_int = -1;

/// How long the accept loop waits after an error that says this process is
/// out of a resource (descriptors, memory), rather than spinning on it.
const ACCEPT_BACKOFF: Duration = Duration::from_millis(250);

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
    /// Hand one of them to a person (`ah agent ask-user`): it becomes an
    /// `interactive_command` inbox item and its auto-termination deadline is
    /// suspended. Answered at once with the item
    /// ([`ControlAnswer::HandedToPerson`]); nothing waits for the person.
    AskUser {
        /// The command id, or a unique prefix of it.
        id: String,
        /// Why a person is needed (`--reason`); absent for the default, the
        /// command's last output line.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// Hand one of them back from the person to the agent ("Hand back to
    /// the agent" on the inbox card): its deadline runs again, from the full
    /// timeout.
    HandBack {
        /// The command id, or a unique prefix of it.
        id: String,
    },
    /// Type a person's keys into one of them that is **with a person** (the
    /// inbox card's terminal): refused for a command that is the agent's.
    /// The keys are not an agent action and appear nowhere but in the
    /// command's terminal ([`PersonKeys`]).
    PersonKeys {
        /// The command id, or a unique prefix of it.
        id: String,
        /// What the person typed.
        keys: PersonKeys,
    },
    /// Terminate one of them that is **with a person** (the inbox card's
    /// kill): refused for a command that is the agent's.
    PersonKill {
        /// The command id, or a unique prefix of it.
        id: String,
    },
    /// Follow one of them's terminal (the inbox card's PTY stream): answered
    /// [`ControlAnswer::Watching`], then a stream of [`WatchFrame`] lines on
    /// the same connection.
    WatchTerminal {
        /// The command id, or a unique prefix of it.
        id: String,
    },
    /// Write raw terminal input bytes to a taken-over command's interactive
    /// terminal (the WebUI subprocess terminal WebSocket). Uses secret-redacting
    /// [`PersonKeys`] so typed passwords are never logged.
    TerminalInput {
        /// The command id, PID, or unique prefix.
        id: String,
        /// Raw bytes to write to the terminal master.
        keys: PersonKeys,
    },
    /// Resize a taken-over command's interactive pseudo-terminal.
    ResizeTerminal {
        /// The command id, PID, or unique prefix.
        id: String,
        /// Terminal columns.
        cols: u16,
        /// Terminal rows.
        rows: u16,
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

impl ControlOp {
    /// Whether this operation **drives** a background process rather than
    /// reading it: `SendKeys` types into its terminal, `Kill` ends its tree.
    ///
    /// Only these two are refused to a sandboxed peer
    /// ([`require_unsandboxed_peer`]). Reading — listing the session's
    /// background processes, or snapshotting one's screen — is what an
    /// investigating agent is *for*
    /// (`specs/Halt-Discovery.md` § "Investigation of silent sessions"), and
    /// refusing it would close the evidence path the read-only boundary
    /// exists to keep open.
    /// The `match` is **exhaustive** rather than a `matches!`: with a
    /// wildcard, an operation added later that drives a process would
    /// default to *not* steering and be answered to a sandboxed peer. This
    /// way it does not compile until somebody classifies it.
    #[must_use]
    pub fn steers(&self) -> bool {
        match self {
            // Handing a command over or back changes who may drive it and
            // whether it is ever auto-terminated: steering, not reading.
            ControlOp::SendKeys { .. }
            | ControlOp::Kill { .. }
            | ControlOp::AskUser { .. }
            | ControlOp::HandBack { .. }
            | ControlOp::PersonKeys { .. }
            | ControlOp::PersonKill { .. }
            | ControlOp::TerminalInput { .. }
            | ControlOp::ResizeTerminal { .. } => true,
            // Following a terminal reads it, as a snapshot does.
            ControlOp::ListBackground {}
            | ControlOp::PtySnapshot { .. }
            | ControlOp::WatchTerminal { .. } => false,
        }
    }

    /// What the operation is called in a refusal.
    #[must_use]
    fn name(&self) -> &'static str {
        match self {
            ControlOp::ListBackground {} => "list-background",
            ControlOp::PtySnapshot { .. } => "pty-snapshot",
            ControlOp::SendKeys { .. } => "send-keys",
            ControlOp::Kill { .. } => "kill",
            ControlOp::AskUser { .. } => "ask-user",
            ControlOp::HandBack { .. } => "hand-back",
            ControlOp::PersonKeys { .. } => "type into",
            ControlOp::PersonKill { .. } => "kill",
            ControlOp::WatchTerminal { .. } => "watch",
            ControlOp::TerminalInput { .. } => "terminal-input",
            ControlOp::ResizeTerminal { .. } => "resize-terminal",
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
    /// When it was handed to a person (`ask-user`), in milliseconds since the
    /// Unix epoch ([`HandoverItem::handed_over_at_ms`]), while it is with
    /// them; its deadline is then suspended and `auto_terminate_in_secs` is
    /// the full timeout it gets back when handed back. Absent while it is the
    /// agent's. No inbox item id: the inbox assigns that.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub with_person_since_ms: Option<u64>,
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
    /// A process was handed to a person (`ask-user`).
    HandedToPerson {
        /// The id resolved from the request's.
        id: String,
        /// The hand-over (session, command and millisecond) and everything
        /// the inbox item shows.
        item: HandoverItem,
    },
    /// A process was handed back to the agent (`hand-back`).
    HandedBack {
        /// The id resolved from the request's.
        id: String,
        /// The session the command belongs to.
        session_id: String,
        /// When the hand-over that ended was made
        /// ([`HandoverItem::handed_over_at_ms`]).
        handed_over_at_ms: u64,
        /// The restarted deadline: seconds until it is auto-terminated
        /// without interaction.
        auto_terminate_in_secs: u64,
    },
    /// `ask-user` or `hand-back` was refused, with a code for each reason so
    /// the CLI can give each its own exit status.
    HandoverRefused {
        /// Why, as a code.
        refusal: HandoverRefusal,
        /// Why, for a human.
        message: String,
    },
    /// The operation was refused. The message is for a human (and for the
    /// agent reading the command's output), never a reason to retry.
    Refused {
        /// Why.
        message: String,
    },
    /// A terminal watch was refused because the endpoint already serves
    /// [`MAX_TERMINAL_WATCHES`] of them; the connection closes. Refused at
    /// once rather than queued.
    TooManyWatchers {
        /// The limit ([`MAX_TERMINAL_WATCHES`]).
        limit: usize,
        /// Why, for a human.
        message: String,
    },
    /// A terminal watch began ([`ControlOp::WatchTerminal`]); its output
    /// follows on the connection as [`WatchFrame`] lines.
    Watching {
        /// The id resolved from the request's.
        id: String,
        /// The terminal's width.
        cols: u16,
        /// The terminal's height.
        rows: u16,
        /// The escape sequences that repaint its screen as the watch began,
        /// base64.
        screen: String,
    },
    /// A taken-over command's terminal was resized.
    Resized {
        /// The id resolved from the request's.
        id: String,
        /// Applied width.
        cols: u16,
        /// Applied height.
        rows: u16,
    },
}

/// One line of a terminal watch after its [`ControlAnswer::Watching`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum WatchFrame {
    /// A chunk the command wrote, base64.
    Output {
        /// The bytes, base64.
        data: String,
    },
    /// Nothing was written for [`WATCH_KEEP_ALIVE`].
    KeepAlive {},
    /// The command's terminal closed (it exited, was terminated, or was
    /// removed); nothing follows.
    Ended {},
}

/// A terminal watch the handler opened ([`BackgroundControl::watch`]).
#[derive(Debug)]
pub struct TerminalWatch {
    /// The command id resolved from the request's.
    pub id: String,
    /// The screen and the output that follows it.
    pub screen: crate::pty_screen::ScreenWatch,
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

    /// Open a watch of the terminal of command `id`
    /// ([`ControlOp::WatchTerminal`]), or say why not.
    ///
    /// # Errors
    ///
    /// The refusal, as an answer, as [`Self::answer`] gives one (boxed: an
    /// answer is large beside the watch).
    fn watch(&self, id: String) -> Result<TerminalWatch, Box<ControlAnswer>> {
        let _ = id;
        Err(Box::new(ControlAnswer::Refused {
            message: "this recorder does not stream a command's terminal".to_string(),
        }))
    }
}

/// The longest socket path a Unix `bind`/`connect` accepts, terminating NUL
/// included: `sun_path` is 104 bytes on macOS and the BSDs, 108 on Linux; the
/// smaller is used everywhere so the path is the same on every platform.
/// <https://man7.org/linux/man-pages/man7/unix.7.html>,
/// <https://man.freebsd.org/cgi/man.cgi?query=unix&sektion=4>
const SOCKET_PATH_LIMIT: usize = 104;

/// The directory holding every recorder's control socket, under the state
/// base (`<state base>/run/background`).
///
/// A session's socket is here whenever its path fits `sun_path`
/// ([`socket_path`]); the other directory it can be in is
/// [`short_control_dir`].
#[must_use]
pub fn control_dir() -> Option<PathBuf> {
    Some(ah_domain_types::ah_run_dir()?.join("background"))
}

/// The directory a control socket is bound in when the state base is too deep
/// for `sun_path`: `/tmp/ah-bg-<uid>`, a `0700` directory of the invoking
/// user (the client refuses any other owner or a group/world-writable mode,
/// so a squatter's directory is not trusted).
///
/// On macOS the state base is `~/Library/Application Support/agent-harbor`,
/// which puts a `<uuid>.sock` path at about 111 bytes for a 7-character user
/// name, past the 104-byte limit: `bind` fails with `InvalidInput`, and every
/// `ah agent kill|list-background` then reports "no recorder".
#[must_use]
pub fn short_control_dir() -> PathBuf {
    // SAFETY: `geteuid` has no preconditions and cannot fail.
    let uid = unsafe { libc::geteuid() };
    PathBuf::from(format!("/tmp/ah-bg-{uid}"))
}

/// The socket path of `session_id`, or `None` when the session id cannot name
/// a file or there is no run directory.
///
/// It is `<state base>/run/background/<session_id>.sock` unless that path
/// does not fit `sun_path`, in which case the socket is `<session_id>.sock` in
/// [`short_control_dir`]. The choice depends on nothing but the session id and
/// the state base, so the recorder and its clients agree on it.
#[must_use]
pub fn socket_path(session_id: &str) -> Option<PathBuf> {
    socket_path_with(&control_dir()?, &short_control_dir(), session_id)
}

/// [`socket_path`] with both directories explicit.
#[must_use]
pub fn socket_path_with(preferred: &Path, short: &Path, session_id: &str) -> Option<PathBuf> {
    let path = socket_path_in(preferred, session_id)?;
    if path.as_os_str().len() < SOCKET_PATH_LIMIT {
        Some(path)
    } else {
        socket_path_in(short, session_id)
    }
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
    let mut all = control_dir().as_deref().map(sessions_in).unwrap_or_default();
    all.extend(sessions_in(&short_control_dir()));
    all.sort();
    all.dedup_by(|a, b| a.0 == b.0);
    all
}

/// A bound, serving control endpoint. Dropping it stops serving and removes
/// the socket, so a session that has ended leaves none behind.
#[must_use = "dropping the endpoint closes the session's control socket"]
pub struct ControlEndpoint {
    path: PathBuf,
    stopping: Arc<AtomicBool>,
    /// Dropping this wakes the accept loop out of its wait.
    wake: Option<UnixStream>,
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
        let path = socket_path(session_id).ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "no agent-harbor run directory to bind the background control socket in, or \
                 the session id cannot name a socket",
            )
        })?;
        let dir = path.parent().unwrap_or(Path::new("/"));
        Self::bind_in(dir, session_id, handler)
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
        // The accept loop waits on the listener and on `wake_rx`. Dropping
        // `wake_tx` (see `Drop`) hangs `wake_rx` up, which ends the wait.
        let (wake_tx, wake_rx) = UnixStream::pair()?;
        let accept = {
            let stopping = Arc::clone(&stopping);
            let handler = Arc::clone(&handler);
            std::thread::Builder::new()
                .name("ah-background-control".into())
                .spawn(move || serve(&listener, &wake_rx, &stopping, &handler))?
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
            wake: Some(wake_tx),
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
        // Closing the wake descriptor wakes the accept loop out of its wait;
        // removing the socket makes a late client fail fast rather than hang.
        self.wake = None;
        let _ = std::fs::remove_file(&self.path);
        if let Some(accept) = self.accept.take() {
            let _ = accept.join();
        }
    }
}

/// What an `accept` error means for the accept loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AcceptFailure {
    /// Nothing is wrong with the listener: the peer went away between the
    /// connection and the accept, or a signal interrupted the call.
    Transient,
    /// This process is out of a resource (descriptors, memory). Backing off
    /// is better than spinning on a descriptor that cannot be allocated, and
    /// the endpoint keeps serving once it clears.
    Exhausted,
    /// The listener itself is unusable (closed, not a socket, an invalid
    /// argument). Retrying would spin for ever.
    Unusable,
}

/// Classify an `accept` error. Pure, so the whole table — including the
/// errnos this host cannot be made to produce on demand — is a unit test.
fn classify_accept_error(error: &std::io::Error) -> AcceptFailure {
    match error.raw_os_error().unwrap_or(0) {
        libc::EINTR | libc::ECONNABORTED => AcceptFailure::Transient,
        libc::EMFILE | libc::ENFILE | libc::ENOBUFS | libc::ENOMEM => AcceptFailure::Exhausted,
        _ => AcceptFailure::Unusable,
    }
}

/// A test-only seam for the **kernel's** answer to the next `accept`.
///
/// The errors this loop exists to survive cannot be provoked from a test: a
/// peer that connects and hangs up is still `accept`ed successfully here (the
/// connection is already established, and the close is read as EOF), the
/// listener is non-blocking so `accept` never returns `EINTR`, and
/// exhausting the descriptor table would take the test harness down with the
/// endpoint. So the test injects the errno and everything the loop then does
/// — classify, log, back off, keep serving or stop — is the real code.
#[cfg(test)]
static NEXT_ACCEPT_ERRNO: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

/// The injected error for this iteration, if a test armed one. Consumed, so
/// one injection fails one `accept`.
#[cfg(test)]
fn injected_accept_error() -> Option<std::io::Error> {
    let errno = NEXT_ACCEPT_ERRNO.swap(0, Ordering::SeqCst);
    (errno != 0).then(|| std::io::Error::from_raw_os_error(errno))
}

#[cfg(not(test))]
fn injected_accept_error() -> Option<std::io::Error> {
    None
}

/// One of a bounded number of places ([`MAX_CONNECTIONS`],
/// [`MAX_TERMINAL_WATCHES`]), held until the guard drops: whichever way a
/// connection ends (answered, watch over, watcher gone, refused, its thread
/// never started), it gives back exactly the slots it took, once.
struct Slot(Arc<AtomicUsize>);

impl Slot {
    /// Take one of `limit` places counted by `count`, or `None` when all are
    /// taken.
    fn take(count: &Arc<AtomicUsize>, limit: usize) -> Option<Self> {
        count
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |held| {
                (held < limit).then_some(held + 1)
            })
            .ok()
            .map(|_| Self(Arc::clone(count)))
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The endpoint's two counts: one-line requests (and watches while their
/// request is read), and terminal watches.
struct Capacity {
    requests: Arc<AtomicUsize>,
    watches: Arc<AtomicUsize>,
}

/// Accept and answer connections until the endpoint is dropped.
fn serve(
    listener: &UnixListener,
    wake: &UnixStream,
    stopping: &AtomicBool,
    handler: &Arc<dyn BackgroundControl>,
) {
    let capacity = Arc::new(Capacity {
        requests: Arc::new(AtomicUsize::new(0)),
        watches: Arc::new(AtomicUsize::new(0)),
    });
    while !stopping.load(Ordering::SeqCst) {
        let accepted = match injected_accept_error() {
            Some(error) => Err(error),
            None => listener.accept(),
        };
        match accepted {
            Ok((stream, _)) => {
                let Some(slot) = Slot::take(&capacity.requests, MAX_CONNECTIONS) else {
                    // At the cap, a peer is dropped rather than queued: these
                    // are interactive, one-shot commands, so a client that
                    // finds the endpoint busy is better off being told at
                    // once than waiting behind a flood. Open watches are not
                    // counted here, so they never bring the endpoint to it.
                    tracing::warn!(
                        component = "ah-background-proc",
                        operation = "control_endpoint",
                        "refusing a control connection: the endpoint is at its connection limit"
                    );
                    drop(stream);
                    continue;
                };
                let handler = Arc::clone(handler);
                let capacity = Arc::clone(&capacity);
                // A thread that cannot be started drops this closure, and
                // the slot in it with it.
                let _ = std::thread::Builder::new()
                    .name("ah-background-control-conn".into())
                    .spawn(move || answer_connection(stream, &handler, slot, &capacity));
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                // Wait on the socket and the wake descriptor rather than
                // spinning: an idle recorder wakes this thread only when a
                // client connects or the endpoint is dropped.
                let mut polls = [
                    libc::pollfd {
                        fd: listener.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    },
                    libc::pollfd {
                        fd: wake.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    },
                ];
                // SAFETY: two live pollfds, owned by this thread's listener
                // and wake stream.
                unsafe { libc::poll(polls.as_mut_ptr(), 2, ACCEPT_POLL_TIMEOUT_MS) };
            }
            Err(error) => {
                // An accept error must never end the endpoint silently: the
                // recorder would keep a socket nobody answers, and every
                // `ah agent …` of this session would hang until its deadline
                // with no record of why.
                match classify_accept_error(&error) {
                    AcceptFailure::Transient => {
                        tracing::debug!(
                            component = "ah-background-proc",
                            operation = "control_endpoint",
                            "a control connection was aborted before it could be accepted \
                             ({error}); still serving"
                        );
                    }
                    AcceptFailure::Exhausted => {
                        tracing::warn!(
                            component = "ah-background-proc",
                            operation = "control_endpoint",
                            "cannot accept a control connection ({error}); retrying after a \
                             short back-off"
                        );
                        std::thread::sleep(ACCEPT_BACKOFF);
                    }
                    AcceptFailure::Unusable => {
                        tracing::error!(
                            component = "ah-background-proc",
                            operation = "control_endpoint",
                            "the background control endpoint stopped serving ({error}); \
                             `ah agent pty-snapshot|send-keys|kill|list-background` cannot \
                             reach this session any more"
                        );
                        return;
                    }
                }
            }
        }
    }
}

/// Whether a peer the kernel attests to run **inside** a sandbox may steer
/// this session's background processes: it may not.
///
/// The directory's `0700` mode and the uid peer check below are a boundary
/// against *other accounts*, and they are the whole boundary this endpoint
/// had. That is enough while every peer holds the user's own authority
/// anyway — an unsandboxed process can debug the recorder itself
/// (`ah_core::recorder_control`, threat model) — and it stopped being
/// enough when Agent Harbor began launching agents of its own that run as
/// this user and must *not* hold it. The investigating agent a silence
/// incident starts (`specs/Halt-Discovery.md` § "Investigation of silent
/// sessions") reads the stalled session's evidence and "cannot send input
/// to the stalled session, resume it or end it"; without this check,
/// `SendKeys` and `Kill` against the session's taken-over commands were
/// exactly that, and the uid check waved them through because the uid is
/// the same.
///
/// The attestation is the kernel's, not the peer's word: on Linux, whether
/// the peer runs in this process's PID namespace, which every Agent Harbor
/// sandbox leaves and no process can re-enter
/// ([`ah_ipc::PeerProcess::sandbox_attestation`]). A peer that cannot be
/// attested is refused on Unix for the same reason the recorder's own
/// steering socket refuses it: "could not tell" is not "is allowed".
///
/// `peer` is the account read when the connection was taken; the request
/// must still come from that process
/// ([`ah_ipc::PeerProcess::still_the_same_peer_on`]).
fn require_unsandboxed_peer(
    peer: &ah_ipc::PeerProcess,
    stream: &UnixStream,
    op: &ControlOp,
) -> Result<(), String> {
    use std::os::fd::AsFd as _;
    peer.still_the_same_peer_on(stream.as_fd()).map_err(|reason| {
        format!(
            "the request to {} came from another process: {reason}",
            op.name()
        )
    })?;
    match peer.sandbox_attestation() {
        ah_ipc::SandboxAttestation::Unsandboxed => Ok(()),
        ah_ipc::SandboxAttestation::Sandboxed(reason) => Err(format!(
            "a sandboxed process cannot {} a background process of this session: {reason}",
            op.name()
        )),
        ah_ipc::SandboxAttestation::Unknown(reason) => Err(format!(
            "the connecting process could not be attested to run outside every sandbox, so it \
             cannot {}: {reason}",
            op.name()
        )),
    }
}

/// Read one request, answer it, close (a terminal watch: stream it first).
/// `slot` is the one-line slot the connection was accepted with; a watch
/// trades it for a watch slot.
fn answer_connection(
    stream: UnixStream,
    handler: &Arc<dyn BackgroundControl>,
    slot: Slot,
    capacity: &Capacity,
) {
    // Read before the request, so that a request another process sends on
    // the connection is told apart (`require_unsandboxed_peer`).
    let peer = ah_ipc::PeerProcess::of_unix_fd(stream.as_raw_fd());
    let response = match read_request(&stream) {
        Ok(request) if request.version != PROTOCOL_VERSION => ControlResponse::refused(format!(
            "this recorder speaks background-control protocol {PROTOCOL_VERSION}, the request \
             is version {}",
            request.version
        )),
        Ok(ControlRequest {
            op: ControlOp::WatchTerminal { id },
            ..
        }) => match Slot::take(&capacity.watches, MAX_TERMINAL_WATCHES) {
            Some(watching) => {
                // From here the watch counts only among the watches.
                drop(slot);
                serve_watch(stream, handler, id);
                drop(watching);
                return;
            }
            None => {
                tracing::warn!(
                    component = "ah-background-proc",
                    operation = "control_endpoint",
                    "refusing a terminal watch: the endpoint already serves \
                     {MAX_TERMINAL_WATCHES} of them"
                );
                ControlResponse::new(ControlAnswer::TooManyWatchers {
                    limit: MAX_TERMINAL_WATCHES,
                    message: format!(
                        "this recorder already streams {MAX_TERMINAL_WATCHES} terminals of its \
                         session, the most it serves at once; close another stream and watch \
                         again"
                    ),
                })
            }
        },
        Ok(request) => match request.op.steers() {
            true => match require_unsandboxed_peer(&peer, &stream, &request.op) {
                Ok(()) => ControlResponse::new(handler.answer(request.op)),
                Err(refusal) => {
                    tracing::warn!(
                        component = "ah-background-proc",
                        operation = "control_endpoint",
                        "refusing a background-control request: {refusal}"
                    );
                    ControlResponse::refused(refusal)
                }
            },
            false => ControlResponse::new(handler.answer(request.op)),
        },
        Err(message) => ControlResponse::refused(message),
    };
    let mut stream = stream;
    if let Ok(mut line) = serde_json::to_vec(&response) {
        line.push(b'\n');
        let _ = stream.write_all(&line);
        let _ = stream.flush();
    }
    drop(slot);
}

/// Write `value` as one JSON line.
fn write_line(stream: &mut UnixStream, value: &impl Serialize) -> std::io::Result<()> {
    let mut line = serde_json::to_vec(value).map_err(std::io::Error::other)?;
    line.push(b'\n');
    stream.write_all(&line)?;
    stream.flush()
}

/// Serve a terminal watch on `stream`: [`ControlAnswer::Watching`] with the
/// screen, then each chunk of output as [`WatchFrame::Output`], a
/// [`WatchFrame::KeepAlive`] after [`WATCH_KEEP_ALIVE`] without one, and
/// [`WatchFrame::Ended`] when the terminal closes. A watcher dropped for
/// falling behind gets no `ended`: its connection just closes, and it
/// watches again for a fresh screen. A write that fails (the watcher left)
/// or blocks past [`WATCH_WRITE_DEADLINE`] ends the watch.
fn serve_watch(mut stream: UnixStream, handler: &Arc<dyn BackgroundControl>, id: String) {
    use base64::Engine as _;
    let base64 = base64::engine::general_purpose::STANDARD;
    let watch = match handler.watch(id) {
        Ok(watch) => watch,
        Err(answer) => {
            let _ = write_line(&mut stream, &ControlResponse::new(*answer));
            return;
        }
    };
    let TerminalWatch { id, screen: watch } = watch;
    let _ = stream.set_write_timeout(Some(WATCH_WRITE_DEADLINE));
    let first = ControlResponse::new(ControlAnswer::Watching {
        id,
        cols: watch.cols,
        rows: watch.rows,
        screen: base64.encode(&watch.screen),
    });
    if write_line(&mut stream, &first).is_err() {
        return;
    }
    loop {
        let frame = match watch.output.recv_timeout(WATCH_KEEP_ALIVE) {
            Ok(chunk) => WatchFrame::Output {
                data: base64.encode(chunk),
            },
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => WatchFrame::KeepAlive {},
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                if !watch.lagged() {
                    let _ = write_line(&mut stream, &WatchFrame::Ended {});
                }
                return;
            }
        };
        if write_line(&mut stream, &frame).is_err() {
            return;
        }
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
    // A socket `accept`ed from a non-blocking listener is itself non-blocking
    // on macOS and the BSDs (Linux resets the flag): without this, a request
    // that has not arrived by the time the read starts fails with `EAGAIN`
    // and a valid command is refused, at random. The read is bounded by the
    // timeout below instead.
    // https://man.freebsd.org/cgi/man.cgi?query=accept&sektion=2
    stream
        .set_nonblocking(false)
        .map_err(|error| format!("the connection could not be made blocking: {error}"))?;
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
    let stream = send_request(socket, op)?;
    let mut answer = String::new();
    BufReader::new((&stream).take(MAX_REQUEST_BYTES)).read_line(&mut answer)?;
    parse_response(&answer)
}

/// The first line of a terminal watch, and the rest of it.
#[derive(Debug)]
pub enum WatchOutcome {
    /// The watch began.
    Watching {
        /// The command id the recorder resolved.
        id: String,
        /// The terminal's width.
        cols: u16,
        /// The terminal's height.
        rows: u16,
        /// The escape sequences that repaint its screen.
        screen: Vec<u8>,
        /// The output that follows.
        frames: WatchFrames,
    },
    /// The recorder answered something else: why it did not watch.
    Refused(ControlAnswer),
}

/// The lines of a terminal watch after its first, as a client reads them.
#[derive(Debug)]
pub struct WatchFrames {
    reader: BufReader<UnixStream>,
}

impl WatchFrames {
    /// The next frame; `None` once the recorder closed the connection.
    ///
    /// # Errors
    ///
    /// The read failed or timed out (nothing, not even a keep-alive, for
    /// well past [`WATCH_KEEP_ALIVE`]), or the line is not a frame.
    pub fn next_frame(&mut self) -> Option<Result<WatchFrame, ControlClientError>> {
        let mut line = String::new();
        match (&mut self.reader).take(MAX_WATCH_LINE_BYTES).read_line(&mut line) {
            Ok(0) => None,
            Ok(_) => Some(
                serde_json::from_str(line.trim_end())
                    .map_err(|error| ControlClientError::Malformed(error.to_string())),
            ),
            Err(error) => Some(Err(ControlClientError::Io(error))),
        }
    }
}

/// Ask the recorder at `socket` to follow the terminal of command `id`
/// ([`ControlOp::WatchTerminal`]).
///
/// # Errors
///
/// [`ControlClientError`]: no watch began, and the recorder said nothing
/// about why.
pub fn watch(socket: &Path, id: &str) -> Result<WatchOutcome, ControlClientError> {
    use base64::Engine as _;
    let stream = send_request(socket, ControlOp::WatchTerminal { id: id.to_string() })?;
    stream.set_read_timeout(Some(WATCH_READ_DEADLINE))?;
    let mut reader = BufReader::new(stream);
    let mut first = String::new();
    (&mut reader).take(MAX_WATCH_LINE_BYTES).read_line(&mut first)?;
    match parse_response(&first)? {
        ControlAnswer::Watching {
            id,
            cols,
            rows,
            screen,
        } => {
            let screen = base64::engine::general_purpose::STANDARD
                .decode(screen.as_bytes())
                .map_err(|error| ControlClientError::Malformed(error.to_string()))?;
            Ok(WatchOutcome::Watching {
                id,
                cols,
                rows,
                screen,
                frames: WatchFrames { reader },
            })
        }
        other => Ok(WatchOutcome::Refused(other)),
    }
}

/// Parse one response line, checking its version.
fn parse_response(line: &str) -> Result<ControlAnswer, ControlClientError> {
    let response: ControlResponse = serde_json::from_str(line.trim_end())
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

/// Connect to the recorder at `socket` and send it `op`; the answer is to be
/// read from the returned stream.
fn send_request(socket: &Path, op: ControlOp) -> Result<UnixStream, ControlClientError> {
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
    Ok(stream)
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
    use std::time::Instant;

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
                ControlOp::AskUser { id, .. } => ControlAnswer::HandoverRefused {
                    refusal: HandoverRefusal::NoTerminal,
                    message: format!("{id} has no terminal"),
                },
                ControlOp::HandBack { id } => ControlAnswer::HandedBack {
                    id,
                    session_id: "ses".to_string(),
                    handed_over_at_ms: 1,
                    auto_terminate_in_secs: 300,
                },
                ControlOp::PersonKeys { id, keys } => ControlAnswer::KeysSent {
                    id,
                    bytes: keys.len(),
                },
                ControlOp::PersonKill { id } => ControlAnswer::Killed {
                    id,
                    survivors: Vec::new(),
                },
                ControlOp::WatchTerminal { id } => ControlAnswer::Refused {
                    message: format!("{id} is watched on a connection of its own"),
                },
                ControlOp::TerminalInput { id, keys } => ControlAnswer::KeysSent {
                    id,
                    bytes: keys.len(),
                },
                ControlOp::ResizeTerminal { id, cols, rows } => {
                    ControlAnswer::Resized { id, cols, rows }
                }
            }
        }
    }

    /// A connection that a process under a Seatbelt profile made and left to
    /// its child before it exited may not drive a background process: the
    /// check asks about the process that connected, which is gone. An
    /// ordinary client is admitted (the control).
    #[cfg(target_os = "macos")]
    #[test]
    #[serial_test::parallel(env)]
    fn a_connection_left_to_a_sandboxed_child_may_not_drive_a_background_process() {
        let op = ControlOp::Kill {
            id: "c-1".to_string(),
        };
        let (ordinary, _other) = UnixStream::pair().expect("socketpair");
        let ordinary_peer = ah_ipc::PeerProcess::of_unix_fd(ordinary.as_raw_fd());
        assert!(
            require_unsandboxed_peer(&ordinary_peer, &ordinary, &op).is_ok(),
            "an ordinary client must be admitted"
        );
        // Where a Mac puts the endpoint, which the default profile reaches.
        use std::os::unix::fs::DirBuilderExt as _;
        let dir = short_control_dir();
        if let Err(error) = std::fs::DirBuilder::new().mode(0o700).create(&dir) {
            assert_eq!(
                error.kind(),
                std::io::ErrorKind::AlreadyExists,
                "create {}",
                dir.display()
            );
        }
        let path = socket_path_in(&dir, &format!("ses_left_{}", std::process::id()))
            .expect("a socket path that fits");
        let _ = std::fs::remove_file(&path);
        // The folder is the real one: the socket goes when the test ends,
        // also when an assertion or a panic ends it.
        struct RemovedOnDrop(PathBuf);
        impl Drop for RemovedOnDrop {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(&self.0);
            }
        }
        let _socket = RemovedOnDrop(path.clone());
        let listener = UnixListener::bind(&path).expect("bind");
        listener.set_nonblocking(true).expect("nonblocking");
        let mut left =
            ah_ipc::peer::seatbelt_peer::spawn_and_leave_to_child(&path).expect("spawn the peer");
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        let server = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "the peer connects within 30s"
                    );
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(error) => panic!("accept: {error}"),
            }
        };
        let peer = ah_ipc::PeerProcess::of_unix_fd(server.as_raw_fd());
        assert!(left.wait_connector().expect("the connector exits"));
        server.set_nonblocking(true).expect("nonblocking");
        let mut byte = [0u8; 1];
        assert!(
            matches!((&server).read(&mut byte), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock),
            "the child must still hold the connection"
        );
        let refused = require_unsandboxed_peer(&peer, &server, &op);
        assert!(
            refused.is_err(),
            "a connection left to a sandboxed child must not drive a background process"
        );
    }

    /// A request that another process sent on a connection is refused, even
    /// when the process that connected runs outside every sandbox: zsh
    /// connects, and a subshell it starts sends the request a second later.
    /// The control: the connecting process's own request on another
    /// connection is admitted. Both scripts end with a builtin, so zsh does
    /// not replace itself with its last command (an exec would give the
    /// connecting process a new pid version, and its attestation would
    /// refuse first). The refusal must be the second read's, and the
    /// connecting process must still be attested unsandboxed then.
    #[cfg(target_os = "macos")]
    #[test]
    #[serial_test::parallel(env)]
    fn a_request_another_process_sent_on_the_connection_is_refused() {
        let op = ControlOp::Kill {
            id: "c-1".to_string(),
        };
        let dir = tempfile::tempdir().expect("scratch");
        let path = dir.path().join("bg.sock");
        let listener = UnixListener::bind(&path).expect("bind");
        let connect = |script: &str| {
            std::process::Command::new("/bin/zsh")
                .arg("-c")
                .arg(script)
                .arg("zsh")
                .arg(&path)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .expect("spawn zsh")
        };
        let serve = |listener: &UnixListener| {
            let (server, _) = listener.accept().expect("accept");
            server.set_read_timeout(Some(Duration::from_secs(10))).expect("timeout");
            let peer = ah_ipc::PeerProcess::of_unix_fd(server.as_raw_fd());
            let mut byte = [0u8; 1];
            (&server).read_exact(&mut byte).expect("the request arrives");
            let answer = require_unsandboxed_peer(&peer, &server, &op);
            (answer, peer.sandbox_attestation())
        };
        let mut own = connect(
            "zmodload zsh/net/socket; zsocket -d 3 \"$1\" || exit 1; /bin/sleep 1; print -n r >&3; /bin/sleep 5; :",
        );
        let (admitted, _) = serve(&listener);
        let mut taken = connect(
            "zmodload zsh/net/socket; zsocket -d 3 \"$1\" || exit 1; { /bin/sleep 1; print -n r >&3; /bin/sleep 5 } & /bin/sleep 10; :",
        );
        let (refused, connector_then) = serve(&listener);
        for child in [&mut own, &mut taken] {
            let _ = child.kill();
            let _ = child.wait();
        }
        assert_eq!(
            admitted,
            Ok(()),
            "the connecting process's own request is admitted"
        );
        assert_eq!(
            connector_then,
            ah_ipc::SandboxAttestation::Unsandboxed,
            "the connecting process still runs outside every sandbox"
        );
        assert!(
            refused
                .as_ref()
                .is_err_and(|reason| reason.contains("came from another process")),
            "a request another process sent on the connection must be refused as one: {refused:?}"
        );
    }

    /// A **sandboxed** peer cannot drive this session's background
    /// processes, and can still read them.
    ///
    /// The peer is a real sandboxed process of this platform's own shape —
    /// on Linux a new user and PID namespace, on macOS a Seatbelt profile
    /// (`ah_ipc::peer::sandboxed_peer`) — and what the investigating agent
    /// session of `specs/Halt-Discovery.md` § "Investigation of silent
    /// sessions" runs in. It connects to the endpoint exactly as
    /// `ah agent send-keys` does and is refused by
    /// [`require_unsandboxed_peer`], which reads the kernel's account of it
    /// rather than anything it says.
    ///
    /// Without that check this cell fails: the peer runs as the same user,
    /// so the uid check that was the endpoint's whole boundary admits it,
    /// and `SendKeys` reaches the handler.
    ///
    /// The reading half is asserted in the same cell on purpose. Refusing
    /// reads would close the evidence path the boundary exists to keep open,
    /// so "refused" and "answered" have to be proved together or the gate can
    /// drift into refusing everything and still pass.
    ///
    /// Windows has no peer attestation at all
    /// (`issues/2026-10-13-windows-cannot-attest-a-recorder-control-peer.org`),
    /// which is why the cell names the two platforms that do rather than
    /// running everywhere.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    #[serial_test::parallel(env)]
    fn a_sandboxed_peer_may_read_a_background_process_and_not_drive_it() {
        let dir = tempfile::tempdir().expect("scratch");
        let handler = Arc::new(Recorded {
            seen: std::sync::Mutex::new(Vec::new()),
        });
        let endpoint =
            ControlEndpoint::bind_in(dir.path(), "ses_sandboxed", handler.clone()).expect("bind");
        let socket = endpoint.socket_path().to_path_buf();

        // One request line, exactly as the client writes it.
        let line = |op: ControlOp| {
            let mut line = serde_json::to_vec(&ControlRequest::new(op)).expect("encode");
            line.push(b'\n');
            line
        };
        let from_a_sandbox = |op: ControlOp| -> ControlAnswer {
            let mut peer = ah_ipc::peer::sandboxed_peer::spawn(&socket, &line(op))
                .expect("start a sandboxed peer");
            let reply = peer.read_until_closed().expect("the endpoint answers");
            assert_eq!(peer.wait().expect("reap the peer"), 0, "the peer connected");
            serde_json::from_slice::<ControlResponse>(reply.trim_ascii_end())
                .expect("a background-control response")
                .answer
        };

        for steering in [
            ControlOp::SendKeys {
                id: "cmd-abc".to_string(),
                keys: KeySequence::from_text("y"),
            },
            ControlOp::Kill {
                id: "cmd-abc".to_string(),
            },
            ControlOp::AskUser {
                id: "cmd-abc".to_string(),
                reason: None,
            },
            ControlOp::HandBack {
                id: "cmd-abc".to_string(),
            },
        ] {
            let name = steering.name();
            match from_a_sandbox(steering) {
                ControlAnswer::Refused { message } => {
                    assert!(
                        message.contains("a sandboxed process cannot") && message.contains(name),
                        "the refusal must name what was refused: {message}"
                    );
                }
                other => panic!("a sandboxed peer must not {name}: {other:?}"),
            }
        }

        assert!(
            matches!(
                from_a_sandbox(ControlOp::ListBackground {}),
                ControlAnswer::Background { .. }
            ),
            "reading is evidence, not steering, and is answered"
        );
        assert!(
            matches!(
                from_a_sandbox(ControlOp::PtySnapshot {
                    id: "cmd-abc".to_string(),
                    max_lines: 24,
                }),
                ControlAnswer::Snapshot { .. }
            ),
            "a backgrounded command's screen is evidence too"
        );

        let seen = handler.seen.lock().unwrap_or_else(|poison| poison.into_inner()).clone();
        assert!(
            seen.iter().all(|op| !op.steers()),
            "no steering request reached the handler: {seen:?}"
        );
        assert_eq!(seen.len(), 2, "both reads did: {seen:?}");
    }

    /// A state base as deep as macOS's `~/Library/Application Support/...`
    /// puts the socket past `sun_path`; the endpoint must still bind and
    /// answer, at the path `socket_path_with` names for it.
    #[test]
    fn a_session_in_a_deep_state_base_still_gets_a_working_socket() {
        let scratch = tempfile::tempdir().expect("scratch");
        let deep = scratch
            .path()
            .join("a-user-home-directory/Library/Application Support/agent-harbor/run/background");
        let session = "26829ac5-a108-4000-9034-8271e8eb070f";
        assert!(
            socket_path_in(&deep, session).expect("path").as_os_str().len() >= SOCKET_PATH_LIMIT,
            "the fixture is deeper than sun_path allows"
        );
        let short = tempfile::Builder::new().prefix("ahbg").tempdir_in("/tmp").expect("short dir");
        let socket = socket_path_with(&deep, short.path(), session).expect("a path");
        assert!(socket.as_os_str().len() < SOCKET_PATH_LIMIT, "{socket:?}");
        let handler = Arc::new(Recorded {
            seen: std::sync::Mutex::new(Vec::new()),
        });
        let _endpoint = ControlEndpoint::bind_in(socket.parent().expect("dir"), session, handler)
            .expect("bind in the directory the path names");
        let answer = request(&socket, ControlOp::ListBackground {});
        assert!(
            matches!(answer, Ok(ControlAnswer::Background { .. })),
            "{answer:?}"
        );
        // A shallow state base keeps the documented location.
        let shallow = Path::new("/s/run/background");
        assert_eq!(
            socket_path_with(shallow, short.path(), "ses_a"),
            Some(shallow.join("ses_a.sock"))
        );
    }

    /// A request that arrives after the endpoint has accepted the connection
    /// is still read. On macOS an accepted socket inherits the listener's
    /// `O_NONBLOCK`, so a read that started before the bytes arrived failed
    /// with `EAGAIN` and the command was refused.
    #[test]
    fn a_request_sent_after_the_connection_is_accepted_is_answered() {
        use std::io::{BufRead, Write};
        let dir = tempfile::tempdir().expect("scratch");
        let handler = Arc::new(Recorded {
            seen: std::sync::Mutex::new(Vec::new()),
        });
        let endpoint = ControlEndpoint::bind_in(dir.path(), "ses_late", handler).expect("bind");
        let mut stream = UnixStream::connect(endpoint.socket_path()).expect("connect");
        // Long enough for the accept loop to take the connection and start
        // reading before there is anything to read.
        std::thread::sleep(std::time::Duration::from_millis(300));
        let mut line = serde_json::to_vec(&ControlRequest::new(ControlOp::ListBackground {}))
            .expect("serialize");
        line.push(b'\n');
        stream.write_all(&line).expect("send");
        let mut answer = String::new();
        std::io::BufReader::new(&stream)
            .read_line(&mut answer)
            .expect("read the answer");
        let response: ControlResponse = serde_json::from_str(answer.trim_end()).expect("response");
        assert!(
            matches!(response.answer, ControlAnswer::Background { .. }),
            "{response:?}"
        );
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
            ControlOp::AskUser {
                id: "cmd-abc".to_string(),
                reason: Some("npm asks for the package name".to_string()),
            },
            ControlOp::HandBack {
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
        assert!(matches!(
            answers.get(4),
            Some(ControlAnswer::HandoverRefused {
                refusal: HandoverRefusal::NoTerminal,
                ..
            })
        ));
        assert!(matches!(
            answers.get(5),
            Some(ControlAnswer::HandedBack {
                auto_terminate_in_secs: 300,
                ..
            })
        ));

        let seen = handler.seen.lock().unwrap_or_else(|poison| poison.into_inner()).clone();
        assert_eq!(seen.len(), 6, "every request reached the handler");
        assert_eq!(
            seen.get(4),
            Some(&ControlOp::AskUser {
                id: "cmd-abc".to_string(),
                reason: Some("npm asks for the package name".to_string()),
            }),
            "the reason crosses the wire unchanged"
        );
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
            r#"{"version":1,"op":{"kind":"ask_user","id":"cmd-a","session_id":"ses_other"}}"#,
            r#"{"version":1,"op":{"kind":"hand_back","id":"cmd-a","timeout":0}}"#,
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

        // `ask_user` without a reason leaves the key out, and a recorder
        // reads its absence as the default reason.
        let ask = ControlRequest::new(ControlOp::AskUser {
            id: "cmd-a".to_string(),
            reason: None,
        });
        let wire = serde_json::to_string(&ask).expect("serialize");
        assert_eq!(
            wire,
            r#"{"version":1,"op":{"kind":"ask_user","id":"cmd-a"}}"#
        );
        assert_eq!(
            serde_json::from_str::<ControlRequest>(&wire).expect("round trip"),
            ask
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

    /// The accept loop survives connections that go away before they can be
    /// served, and keeps answering afterwards.
    ///
    /// This is the shape that used to end the endpoint: `accept` can fail for
    /// a reason that is not `WouldBlock` — a peer that closed between the
    /// connection and the accept (`ECONNABORTED`), a signal (`EINTR`), a
    /// momentary shortage of descriptors — and the loop returned on all of
    /// them without a word, leaving the recorder with a socket nobody
    /// answers and every `ah agent …` of the session hanging until its
    /// deadline with no record of why.
    #[test]
    fn the_endpoint_keeps_serving_after_connections_that_go_away() {
        let dir = tempfile::tempdir().expect("scratch");
        let handler = Arc::new(Recorded {
            seen: std::sync::Mutex::new(Vec::new()),
        });
        let endpoint = ControlEndpoint::bind_in(dir.path(), "ses_aborted", handler).expect("bind");
        let socket = endpoint.socket_path().to_path_buf();

        // Connect and hang up at once, many times over: whatever the kernel
        // hands the accept loop for these, it must still be serving.
        for _ in 0..64 {
            match UnixStream::connect(&socket) {
                Ok(stream) => {
                    let _ = stream.shutdown(std::net::Shutdown::Both);
                    drop(stream);
                }
                // A connection refused here would itself be the bug.
                Err(error) => panic!("the endpoint stopped accepting connections: {error}"),
            }
        }

        // Polled rather than asked once: those 64 connections each cost a
        // short-lived thread, and a request that arrives while
        // `MAX_CONNECTIONS` of them are still in flight is deliberately
        // refused at the door (a `BrokenPipe` for the client). That is the
        // endpoint working as specified, not the regression under test — an
        // endpoint whose loop has returned never answers at all, and the
        // deadline is what distinguishes the two.
        assert!(
            serves(&socket),
            "the endpoint still answers after the aborted connections"
        );

        // And the errors themselves, which this host will not produce on
        // demand (see `NEXT_ACCEPT_ERRNO`): each is injected as the kernel's
        // answer to one `accept`, and the endpoint must answer afterwards.
        // `EMFILE` additionally costs the loop its `ACCEPT_BACKOFF`.
        for errno in [libc::ECONNABORTED, libc::EINTR, libc::EMFILE, libc::ENOMEM] {
            NEXT_ACCEPT_ERRNO.store(errno, Ordering::SeqCst);
            // Wake the loop so it reaches the injected failure rather than
            // sitting in its poll; this connection is the one that fails.
            let _ = UnixStream::connect(&socket);
            assert!(
                serves(&socket),
                "the endpoint still serves after an accept that failed with errno {errno}"
            );
        }

        // The other direction: a listener that is genuinely unusable must
        // stop the loop rather than spin on it for ever.
        NEXT_ACCEPT_ERRNO.store(libc::EBADF, Ordering::SeqCst);
        let _ = UnixStream::connect(&socket);
        assert!(
            stops_serving(&socket),
            "an accept that fails with EBADF ends the accept loop instead of spinning"
        );
        // The loop has returned, so `Drop` must not wait on an answer.
        drop(endpoint);
    }

    /// How long the two predicates below give the endpoint to settle.
    const SETTLE: Duration = Duration::from_secs(10);

    /// Whether the endpoint at `socket` answers a request right now.
    fn answers(socket: &Path) -> bool {
        matches!(
            request(socket, ControlOp::ListBackground {}),
            Ok(ControlAnswer::Background { .. })
        )
    }

    /// Whether the endpoint answers within [`SETTLE`]. Polled rather than
    /// asked once, so a request refused at `MAX_CONNECTIONS` — which is the
    /// endpoint working as specified — is retried, while an accept loop that
    /// has returned never answers and runs the deadline out.
    fn serves(socket: &Path) -> bool {
        poll_until(SETTLE, || answers(socket))
    }

    /// Whether the endpoint has stopped answering within [`SETTLE`].
    fn stops_serving(socket: &Path) -> bool {
        poll_until(SETTLE, || !answers(socket))
    }

    /// Poll `done` until it is true or `budget` is spent.
    fn poll_until(budget: Duration, mut done: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + budget;
        while Instant::now() < deadline {
            if done() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        done()
    }

    /// Which `accept` errors end the endpoint and which it must survive.
    ///
    /// The loop used to `return` on every error that was not `WouldBlock`,
    /// which left the recorder holding a socket nobody answers and every
    /// `ah agent …` of that session hanging until its deadline with no
    /// record of why. Only an unusable listener may stop it.
    #[test]
    fn only_an_unusable_listener_ends_the_accept_loop() {
        let classify =
            |errno: libc::c_int| classify_accept_error(&std::io::Error::from_raw_os_error(errno));
        for transient in [libc::EINTR, libc::ECONNABORTED] {
            assert_eq!(classify(transient), AcceptFailure::Transient, "{transient}");
        }
        for exhausted in [libc::EMFILE, libc::ENFILE, libc::ENOBUFS, libc::ENOMEM] {
            assert_eq!(classify(exhausted), AcceptFailure::Exhausted, "{exhausted}");
        }
        for unusable in [libc::EBADF, libc::ENOTSOCK, libc::EINVAL, libc::EFAULT] {
            assert_eq!(classify(unusable), AcceptFailure::Unusable, "{unusable}");
        }
        // An error the OS did not number says nothing about the listener,
        // and a loop that cannot tell must not keep spinning on it.
        assert_eq!(
            classify_accept_error(&std::io::Error::other("no errno")),
            AcceptFailure::Unusable
        );
    }

    #[test]
    fn a_session_id_that_is_not_a_plain_identifier_names_no_socket() {
        let dir = Path::new("/run/background");
        assert!(socket_path_in(dir, "ses_abc-1.2").is_some());
        for bad in ["", "../escape", "a/b", ".hidden"] {
            assert!(socket_path_in(dir, bad).is_none(), "{bad}");
        }
    }

    /// The preferred socket path is kept only while it fits `sun_path` with
    /// its terminating NUL, so the longest one kept is `SOCKET_PATH_LIMIT - 1`
    /// bytes; a path of exactly `SOCKET_PATH_LIMIT` bytes (which `bind` would
    /// refuse on macOS) moves to the short directory.
    #[test]
    fn the_preferred_socket_path_is_kept_only_while_it_fits_sun_path() {
        let short = Path::new("/tmp/ahbg");
        let session = "ses_fit";
        let suffix = format!("/{session}.sock").len();
        // A directory `/ddd…` of `width + 1` bytes.
        let dir_of = |width: usize| PathBuf::from(format!("/{}", "d".repeat(width)));

        let fits = dir_of(SOCKET_PATH_LIMIT - 1 - suffix - 1);
        let kept = socket_path_with(&fits, short, session).expect("a path");
        assert_eq!(kept, fits.join("ses_fit.sock"));
        assert_eq!(kept.as_os_str().len(), SOCKET_PATH_LIMIT - 1);

        let too_long = dir_of(SOCKET_PATH_LIMIT - suffix - 1);
        assert_eq!(
            socket_path_in(&too_long, session).expect("path").as_os_str().len(),
            SOCKET_PATH_LIMIT
        );
        assert_eq!(
            socket_path_with(&too_long, short, session),
            Some(short.join("ses_fit.sock"))
        );
    }

    /// A long session id that can still name a file names a socket, and one
    /// past what a file name can hold (`NAME_MAX`, 255 bytes) does not.
    #[test]
    fn a_long_session_id_names_a_socket_only_while_it_can_name_a_file() {
        let dir = Path::new("/run/background");
        assert_eq!(
            socket_path_in(dir, &"s".repeat(128)),
            Some(dir.join(format!("{}.sock", "s".repeat(128))))
        );
        assert!(socket_path_in(dir, &"s".repeat(300)).is_none());
    }
}
