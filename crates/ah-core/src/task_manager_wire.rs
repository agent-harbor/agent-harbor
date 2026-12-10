// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared wire protocol between the task manager and recorder.
//!
//! The task manager IPC endpoint is a bidirectional stream used by
//! `ah agent record` to stream live session events back to the task manager
//! and to receive interactive control messages (e.g. injected user input)
//! while the agent is running. Messages are length-prefixed SSZ payloads
//! using the union below.
//!
//! ## Socket path allocation
//!
//! Use [`portable_socket_path`] for stable, discoverable endpoint names whose
//! lifetime is managed elsewhere. Use [`ScopedSocketPath`] when an endpoint can
//! live in a private randomized directory. The scoped form budgets and creates
//! the directory and final socket path together, so callers cannot accidentally
//! omit a generated pathname component from the Unix socket-length check.

use ah_rest_api_contract::types::SessionEvent;
use ssz::{Decode, Encode};
use ssz_derive::{Decode as SszDecode, Encode as SszEncode};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Current recorder/runner protocol version spoken by this build.
pub const RUNNER_PROTOCOL_VERSION_CURRENT: u16 = 2;

/// Oldest recorder/runner protocol version this daemon may adopt.
pub const RUNNER_PROTOCOL_VERSION_MIN_SUPPORTED: u16 = 1;

/// Maximum accepted size of the opening task-manager socket registration.
///
/// Registrations contain only a session identifier and small fixed metadata;
/// bounding the caller-declared frame length prevents an unauthenticated local
/// peer from forcing an arbitrary allocation before it is classified.
pub const MAX_TASK_MANAGER_REGISTRATION_BYTES: usize = 64 * 1024;

/// Maximum time an accepted local peer may hold a task-manager connection
/// before completing its opening registration frame.
pub const TASK_MANAGER_REGISTRATION_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(5);

/// Defensible upper bound for every task-manager frame, checked before payload
/// allocation. Session events and PTY chunks are expected to be substantially
/// smaller; 16 MiB leaves headroom while preventing a peer-controlled `u32`
/// declaration from forcing a multi-gigabyte allocation.
pub const MAX_TASK_MANAGER_FRAME_BYTES: usize = 16 * 1024 * 1024;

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
    /// ACP launcher -> task manager: opening handshake for a dedicated
    /// structured-prompt reverse channel.
    ///
    /// This is intentionally distinct from recorder/runner registration. A
    /// recorder whose ordinary session id happens to share a string prefix
    /// must never be reclassified as a prompt consumer. The payload is the
    /// UTF-8 session id and must be non-empty. Appended last to preserve every
    /// existing union selector.
    RegisterPromptSubscriber(Vec<u8>),
    /// Task manager -> ACP launcher: a durable structured prompt with the stable
    /// operation identity used for deduplication and acknowledgement.
    SendPromptOperation(PromptOperationPayload),
    /// ACP launcher -> task manager: the actual interactive consumer accepted or
    /// explicitly rejected a stable prompt operation.
    PromptDeliveryAck(PromptDeliveryAckPayload),
    /// Task manager -> ACP launcher: registration was validated and the reverse
    /// channel is ready. A launcher must receive this before waiting for prompts.
    PromptSubscriberReady(u8),
    /// Task manager -> ACP launcher: a terminal session status has reached the
    /// task manager's authoritative lifecycle state. The launcher keeps its
    /// structured-prompt subscriber registered until this acknowledgement so
    /// clients cannot observe a live session after its only prompt consumer was
    /// removed. `0` advertises support for this publication barrier and `1`
    /// acknowledges that terminal publication completed.
    TerminalStatusPublished(u8),
    /// Recorder/runner/ACP launcher → task manager: the producer has flushed
    /// every event it will ever send on this connection. It is the explicit,
    /// in-band spelling of a clean producer half-close, and the task manager
    /// treats it exactly like one: the last status frame received before it is
    /// the authoritative process-exit status rather than a turn-level failure.
    ///
    /// A producer that half-closes its write side conveys the same thing and the
    /// task manager still honors that. This explicit frame exists because
    /// half-close is **not portable**: on Windows the task-manager socket is a
    /// named pipe, and a named pipe has no half-close at all. Tokio implements
    /// `NamedPipeClient`'s `AsyncWrite::poll_shutdown` as a plain `poll_flush`,
    /// so a `shutdown().await` there is a no-op with respect to EOF and the task
    /// manager would never observe the barrier — it would keep the session
    /// `Running` forever and never send the publication acknowledgement the
    /// launcher is waiting for. A named-pipe instance can only be torn down
    /// wholesale (`DisconnectNamedPipe`/`CloseHandle`), which destroys the
    /// reverse direction the acknowledgement travels on. See
    /// <https://learn.microsoft.com/en-us/windows/win32/ipc/named-pipe-operations>
    /// and
    /// <https://docs.rs/tokio/latest/tokio/net/windows/named_pipe/struct.NamedPipeClient.html>.
    ///
    /// The value is a version byte; [`PRODUCER_DRAINED_VERSION_CURRENT`] is the
    /// only value defined today. A peer that predates this frame fails to decode
    /// it, logs it as an unknown payload, and falls back to the legacy EOF
    /// barrier — so producers may send it unconditionally. Appended last to keep
    /// every prior SSZ union selector stable.
    ProducerDrained(u8),
    /// PTY recorder → task manager: opening handshake of the recorder's
    /// **control** connection — the one terminal followers are fed from
    /// (`PtyData` / `PtyResize` / `PtyExit` / `CommandChunk`) and the one
    /// `InjectInput` / `PtyResize` / `Signal` travel back down
    /// (`specs/Auto-Daemonization.md` § "The two-process model").
    ///
    /// It replaces the raw length-prefixed UTF-8 session id the recorder used
    /// to open with. Only the REST executor's private socket understood that
    /// opener; the per-user daemon's `task_manager_sock` — the socket every
    /// CLI-launched session is told about — only reads framed registrations,
    /// so it dropped the connection and the recorder's inbound reader died
    /// with "early eof". A typed opener is the same on both listeners.
    ///
    /// This is distinct from [`Self::RegisterSession`] / [`Self::RegisterRunner`]
    /// (event producers, which must never take over a session's input route)
    /// and from [`Self::RegisterPromptSubscriber`]. Appended last to keep every
    /// prior SSZ union selector stable.
    ///
    /// Naming a session id is not enough — every agent can reach this socket.
    /// The task manager answers with [`Self::RecorderControlVerdict`] and
    /// serves the connection only when the kernel attests that the connecting
    /// process runs outside every sandbox and the session has no live recorder
    /// of another identity; the payload's
    /// [`crate::recorder_control::RecorderControlCapability`] is that identity
    /// (see [`crate::recorder_control`]).
    ///
    /// After an accepted verdict the recorder sends [`Self::BacklogFloor`]
    /// with the PTY byte offset of the next `PtyData` it forwards, and again
    /// whenever it skipped bytes (a reconnect, a full queue), so a follower can
    /// stitch the terminal stream to the session's `recording.ahr` without
    /// gaps or repeats.
    RegisterRecorderControl(RegisterRecorderControlPayload),
    /// Task manager → PTY recorder: the answer to a
    /// [`Self::RegisterRecorderControl`] opener —
    /// [`RECORDER_CONTROL_ACCEPTED`] or [`RECORDER_CONTROL_REFUSED`]. It is the
    /// first frame the task manager sends on the connection, so no input can
    /// reach the recorder before it. A refused connection is closed after it; a
    /// recorder may retry later (with backoff), since a live recorder of
    /// another identity that held the session may since have gone. Appended
    /// last to keep every prior SSZ union selector stable.
    RecorderControlVerdict(u8),
    /// Follower → recorder: the first frame a viewer sends when it wants the
    /// session's screen snapshot rather than the retained backlog frames
    /// (Live-Upgrades LU-M3, `specs/Live-Upgrades-M3-Snapshot-Attach-Design.md`).
    /// The value is a version byte; [`SCREEN_BACKLOG_REQUEST_CURRENT`] is the
    /// only value defined today. A recorder that predates this frame fails to
    /// decode it and logs it as an unknown payload, so a viewer may send it
    /// unconditionally. Appended last to keep every prior SSZ union selector
    /// stable.
    ScreenBacklogRequest(u8),
    /// Task manager → recorder: prepare to replace the agent executable
    /// (Live-Upgrades "Stop and resume", step 1). The runner waits for a safe
    /// checkpoint, captures the session, copies the agent's native session
    /// files, fences its viewers and answers with [`Self::UpgradePrepared`].
    /// It does not stop the agent. A recorder that predates this frame fails
    /// to decode it, and its control link
    /// (`ah_tui::recorder_control_link::read_inbound`) reads a decode error as
    /// a lost connection: it drops the link and reconnects with backoff, so
    /// the request is lost and the session's control link flaps once. Nothing
    /// else happens to the session, and the daemon asks once for each pending
    /// change, so it does not repeat. Appended last to keep every prior SSZ
    /// union selector stable.
    PrepareUpgrade(PrepareUpgradePayload),
    /// Recorder → follower (and the task manager, which follows the session):
    /// the runner is about to replace the agent (Live-Upgrades step 2, the
    /// fence). From this frame on a viewer draws the upgrade placeholder and
    /// buffers keystrokes instead of sending them. Appended last to keep every
    /// prior SSZ union selector stable.
    RunnerReplacing(RunnerReplacingPayload),
    /// Recorder → task manager: the answer to [`Self::PrepareUpgrade`], once
    /// the runner has fenced its viewers or has aborted the transition.
    /// Appended last to keep every prior SSZ union selector stable.
    UpgradePrepared(UpgradePreparedPayload),
    /// Recorder → follower: the transition that [`Self::RunnerReplacing`]
    /// announced was aborted after the fence (the hand-off could not be
    /// written, the input line did not empty), so the session goes on with the
    /// runner that sent it (Live-Upgrades "Stop and resume", step 3, abort
    /// after the fence). A viewer lifts its upgrade placeholder, repaints and
    /// sends the keystrokes it buffered. Like `RunnerReplacing` it goes to the
    /// followers connected now and is not kept in the backlog. Appended last
    /// to keep every prior SSZ union selector stable.
    RunnerReplacingAborted(RunnerReplacingAbortedPayload),
    /// Remote-session daemon → recorder, on the command-exec channel: how
    /// the child that the [`Self::PtyExit`] just sent ended, sent right
    /// **after** that `PtyExit`, after which the daemon closes the channel
    /// (`specs/Session-Activity-States.md` § How an execution ends,
    /// decision 4; `specs/SSH-Remote-Sessions.md` §4.5). `PtyExit` carries
    /// only a code, and a signal death's code is `1`, so without this frame
    /// a remote signal death reads as a crash.
    ///
    /// It comes after `PtyExit`, not before, because a recorder that
    /// predates it stops reading at `PtyExit` and so never sees it; a frame
    /// before `PtyExit` would end that recorder's remote reader, which stops
    /// at the first frame it cannot decode, and cost it the exit. A reader
    /// ignores a payload whose `version` it does not know. Appended last to
    /// keep every prior SSZ union selector stable.
    PtyExitSignal(PtyExitSignalPayload),
    /// Task manager → recorder: the Manager's answer (UTF-8 option label or
    /// free-form text) to the currently PARKED native-TUI question, which the
    /// recorder drives through `RecorderQuestionPipe` exactly as it does a
    /// human's [`Self::DeliverQuestionAnswer`]
    /// (`specs/Agent-Question-Automation.md` § Delivering to a held question).
    /// A separate frame because the two must not be confused: a human answer
    /// marks the session attended (HD-AREQ2) and resumes it as `Human`; this
    /// one does neither and resumes it as `Manager`, which the Prevented-Halts
    /// metric counts. A recorder that predates it fails to decode it, and the
    /// question stays parked for a person. Appended last to keep every prior
    /// SSZ union selector stable.
    DeliverManagerQuestionAnswer(Vec<u8>),
    /// Follower → recorder, on the session socket: acknowledge every frame
    /// this connection sent before this one, with
    /// [`Self::SessionControlAck`] carrying the same id. A command-only client
    /// (one that sends `InjectInput`, `Signal`, `PtyResize` or
    /// `DeliverQuestionAnswer` and goes) sends it after its frames and keeps
    /// the connection until the answer comes, so it is still connected when
    /// the recorder accepts and attests it: on macOS the kernel stops
    /// reporting a peer's pid once it has closed, and a peer the recorder
    /// cannot attest may not steer (`specs/Auto-Daemonization.md`, the session
    /// socket's steering rule; [`crate::session_control`]). A recorder that
    /// predates this frame fails to decode it; the PTY recorder then closes
    /// the connection. Appended last to keep every prior SSZ union selector
    /// stable.
    SessionControlAckRequest(u64),
    /// Recorder → the follower that sent a [`Self::SessionControlAckRequest`]:
    /// what became of the frames it sent before it. Sent to that connection
    /// only, never broadcast or kept in the backlog, and only when asked for,
    /// so no follower that predates it ever receives it. Appended last to
    /// keep every prior SSZ union selector stable.
    SessionControlAck(SessionControlAckPayload),
    /// Recorder → daemon, the first frame of a connection of its own:
    /// subscribe to the daemon's native-watch hub for the native session
    /// files this recording's discovery would watch
    /// (`specs/AHR-Event-Fusion.md` § "Discovery wakeups through the
    /// daemon"). Sent again on the same connection, it replaces the
    /// subscription. A daemon that predates it fails to decode the frame and
    /// drops the connection, which the recorder takes as "watch for
    /// yourself". Appended last to keep every prior SSZ union selector
    /// stable.
    RegisterNativeWatchSubscriber(NativeWatchSubscriptionPayload),
    /// Daemon → a native-watch subscriber: whether the subscription is
    /// served. A refusal (or this frame sent later with `accepted == 0`)
    /// ends it; the recorder watches for itself. Appended last to keep every
    /// prior SSZ union selector stable.
    NativeWatchVerdict(NativeWatchVerdictPayload),
    /// Daemon → a native-watch subscriber: native session files its
    /// subscription covers changed. Sent only on a subscriber's own
    /// connection, so no recorder that predates it ever receives it.
    /// Appended last to keep every prior SSZ union selector stable.
    NativeFilesChanged(NativeFilesChangedPayload),
    /// Daemon → an event producer that asked for acknowledgements
    /// ([`SessionEventSeqPayload::delivery_acknowledgements_request`]): every
    /// event the producer numbered up to `last_written_seq` is in the
    /// session's `events.ahr`. Sent on that producer's own connection only,
    /// so no producer that predates it ever receives it
    /// (`specs/Auto-Daemonization.md` § "Foreground reconnection (daemon
    /// restart)", "Delivery acknowledgements"). Appended last to keep every
    /// prior SSZ union selector stable.
    EventsAcknowledged(EventsAcknowledgedPayload),
    /// Daemon → a session: interrupt the agent's current turn and keep the
    /// session, as "Esc to interrupt" in the agent's own terminal does
    /// (`specs/REST-Service/API.md` § Interrupt the Current Turn). Sent on
    /// the session's turn-control link ([`Self::RegisterTurnControl`]), whose
    /// ACP client sends the agent `session/cancel`, or else on its recorder's
    /// control link, whose recorder types the agent's interrupt keys. The
    /// value is a version byte, [`INTERRUPT_TURN_CURRENT`]. A recorder that
    /// predates it ignores it as a frame not addressed to it. Appended last to
    /// keep every prior SSZ union selector stable.
    InterruptTurn(u8),
    /// ACP client → task manager: the opening frame of a turn-control link
    /// for the session it names (UTF-8). The task manager sends
    /// [`Self::InterruptTurn`] on it and nothing else; the link carries no
    /// prompts, so a launcher that takes none (the one-turn REST launcher)
    /// registers it too. Appended last to keep every prior SSZ union selector
    /// stable.
    RegisterTurnControl(Vec<u8>),
    /// Daemon → recorder: a person's decision on a sudo or egress request the
    /// session's launcher parked (`specs/Sandboxing/Sudo-Broker.md`
    /// § Approval transport). The recorder hands it to the launcher over the
    /// gate link. Sent on the recorder's attested control link only, never
    /// its session socket, which followers reach. Its credential is never
    /// logged ([`GateDecisionPayload`]'s `Debug` hides it). A recorder that
    /// predates it cannot decode it and drops its control link (which it then
    /// reconnects), so a sender must not resend it to such a recorder.
    /// Appended last to keep every prior SSZ union selector stable.
    GateDecision(GateDecisionPayload),
}

/// Payload of [`TaskManagerMessage::GateDecision`].
#[derive(Clone, PartialEq, Eq, SszEncode, SszDecode)]
pub struct GateDecisionPayload {
    /// `sudo` or `egress`, UTF-8.
    pub gate: Vec<u8>,
    /// The broker's request id.
    pub request_id: u64,
    /// 0 allow, 1 deny, 2 allow and persist, 3 deny and persist.
    pub verdict: u8,
    /// For a persisting verdict: 0 session, 1 user, 2 project, 3
    /// organization.
    pub scope: u8,
    /// Whether [`Self::credential`] is set.
    pub has_credential: bool,
    /// The fallback backend's transient credential, UTF-8. Never logged.
    pub credential: Vec<u8>,
}

impl std::fmt::Debug for GateDecisionPayload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GateDecisionPayload")
            .field("gate", &String::from_utf8_lossy(&self.gate))
            .field("request_id", &self.request_id)
            .field("verdict", &self.verdict)
            .field("scope", &self.scope)
            .field("credential", &self.has_credential.then_some("<redacted>"))
            .finish()
    }
}

/// The only version of [`TaskManagerMessage::InterruptTurn`] defined today.
pub const INTERRUPT_TURN_CURRENT: u8 = 1;

/// The version of the native-watch payloads this build sends and
/// understands. A payload of another version is refused as unknown.
pub const NATIVE_WATCH_VERSION_CURRENT: u8 = 1;

/// One root of [`NativeWatchSubscriptionPayload`].
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct NativeWatchRootPayload {
    /// The root's path (Unix: its bytes; Windows: UTF-8).
    pub path: Vec<u8>,
    /// `1` when only the entries named in `only` can hold the launch's
    /// sessions; `0` for the whole root.
    pub narrowed: u8,
    /// The names of those entries (UTF-8).
    pub only: Vec<Vec<u8>>,
}

/// Payload of [`TaskManagerMessage::RegisterNativeWatchSubscriber`].
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct NativeWatchSubscriptionPayload {
    /// [`NATIVE_WATCH_VERSION_CURRENT`].
    pub version: u8,
    /// The recording's session id (UTF-8), for the daemon's logs.
    pub session_id: Vec<u8>,
    pub roots: Vec<NativeWatchRootPayload>,
    /// Directories beside the roots whose files discovery reads (paths as in
    /// [`NativeWatchRootPayload::path`]).
    pub side_dirs: Vec<Vec<u8>>,
}

/// Payload of [`TaskManagerMessage::NativeWatchVerdict`].
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct NativeWatchVerdictPayload {
    /// [`NATIVE_WATCH_VERSION_CURRENT`].
    pub version: u8,
    /// `1`: served; `0`: not (any longer), see `reason`.
    pub accepted: u8,
    /// UTF-8: why not; empty when accepted.
    pub reason: Vec<u8>,
}

/// [`NativeFilesChangedPayload::kinds`]: only the file's data changed.
pub const NATIVE_FILE_CHANGE_DATA: u8 = 0;
/// [`NativeFilesChangedPayload::kinds`]: created, removed, renamed or its
/// metadata changed. A reader takes any other value as this.
pub const NATIVE_FILE_CHANGE_STRUCTURE: u8 = 1;

/// Payload of [`TaskManagerMessage::NativeFilesChanged`].
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct NativeFilesChangedPayload {
    /// [`NATIVE_WATCH_VERSION_CURRENT`].
    pub version: u8,
    /// `1`: changes were lost; a full pass is due.
    pub rescan: u8,
    /// The changed paths (as in [`NativeWatchRootPayload::path`]).
    pub paths: Vec<Vec<u8>>,
    /// The kind of each change of `paths`, index for index
    /// ([`NATIVE_FILE_CHANGE_DATA`], [`NATIVE_FILE_CHANGE_STRUCTURE`]).
    pub kinds: Vec<u8>,
}

/// [`SessionControlAckPayload::verdict`]: the connection may not steer the
/// session (it is not attested to run outside every sandbox); its steering
/// frames were dropped.
pub const SESSION_CONTROL_REFUSED: u8 = 0;
/// [`SessionControlAckPayload::verdict`]: the connection may steer, and every
/// frame it sent since its previous request was handed to the session.
pub const SESSION_CONTROL_APPLIED: u8 = 1;
/// [`SessionControlAckPayload::verdict`]: the connection may steer, but at
/// least one frame since its previous request was not applied (an invalid
/// resize, a frame this recorder does not take over its session socket, or a
/// session loop that has gone); [`SessionControlAckPayload::reason`] says
/// which.
pub const SESSION_CONTROL_NOT_APPLIED: u8 = 2;

/// Payload of [`TaskManagerMessage::SessionControlAck`].
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct SessionControlAckPayload {
    /// The id of the [`TaskManagerMessage::SessionControlAckRequest`] answered.
    pub id: u64,
    /// [`SESSION_CONTROL_APPLIED`], [`SESSION_CONTROL_REFUSED`] or
    /// [`SESSION_CONTROL_NOT_APPLIED`]. A reader takes any other value as
    /// not applied.
    pub verdict: u8,
    /// UTF-8 text: why the frames were refused or not applied; empty when
    /// applied.
    pub reason: Vec<u8>,
}

impl SessionControlAckPayload {
    /// The answer to request `id`.
    pub fn new(id: u64, verdict: u8, reason: &str) -> Self {
        Self {
            id,
            verdict,
            reason: reason.as_bytes().to_vec(),
        }
    }
}

/// The version of [`PtyExitSignalPayload`] this build sends and understands.
///
/// The payload is a fixed SSZ container, so the version can only tell apart
/// payloads of the same layout; a change of its fields needs a new variant.
/// A payload of another layout fails to decode, which the reader takes as no
/// signal known, as it does for an unknown version.
pub const PTY_EXIT_SIGNAL_VERSION_CURRENT: u8 = 1;

/// Payload of [`TaskManagerMessage::PtyExitSignal`].
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct PtyExitSignalPayload {
    /// [`PTY_EXIT_SIGNAL_VERSION_CURRENT`].
    pub version: u8,
    /// `1` if the child died by a signal, `0` if it exited (or the sender
    /// cannot tell).
    pub signaled: u8,
    /// The signal number, `0` when the sender's platform does not say which
    /// (the remote daemon's PTY backend reports only that it was a signal).
    pub signal: u32,
}

impl PtyExitSignalPayload {
    /// The payload for an exit, `signaled` or not, with an unknown signal
    /// number.
    pub fn for_exit(signaled: bool) -> Self {
        Self {
            version: PTY_EXIT_SIGNAL_VERSION_CURRENT,
            signaled: u8::from(signaled),
            signal: 0,
        }
    }

    /// Whether the child died by a signal, or `None` for a payload whose
    /// version this build does not know (read as if no frame had come).
    pub fn signaled(&self) -> Option<bool> {
        (self.version == PTY_EXIT_SIGNAL_VERSION_CURRENT).then_some(self.signaled != 0)
    }
}

/// The version byte of [`TaskManagerMessage::ScreenBacklogRequest`] this build
/// sends and understands.
pub const SCREEN_BACKLOG_REQUEST_CURRENT: u8 = 1;

/// Payload of [`TaskManagerMessage::PrepareUpgrade`].
///
/// Both fields are UTF-8 text carried as bytes, like every payload of this
/// union, and are what the daemon's own recheck found: they identify the
/// pending change the runner is asked to prepare for, and are not trusted
/// further than that (the runner starts nothing from them in this step).
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct PrepareUpgradePayload {
    /// The agent executable a new launch would run now.
    pub target_agent: Vec<u8>,
    /// The program the new runner (and the resume command) is started from:
    /// the `ah` launcher executable of the Agent Harbor build to move to
    /// (`<runtime root>/bin/ah`), an executable file and not the runtime root.
    /// Empty when the request names none: the old runner then uses its own
    /// executable.
    pub target_runner: Vec<u8>,
}

impl PrepareUpgradePayload {
    pub fn new(target_agent: &str, target_runner: &str) -> Self {
        Self {
            target_agent: target_agent.as_bytes().to_vec(),
            target_runner: target_runner.as_bytes().to_vec(),
        }
    }

    pub fn target_agent_text(&self) -> String {
        String::from_utf8_lossy(&self.target_agent).into_owned()
    }

    pub fn target_runner_text(&self) -> String {
        String::from_utf8_lossy(&self.target_runner).into_owned()
    }
}

/// [`RunnerReplacingPayload::reason`] of an agent upgrade.
pub const RUNNER_REPLACING_UPGRADE: &str = "upgrade";

/// Payload of [`TaskManagerMessage::RunnerReplacing`].
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct RunnerReplacingPayload {
    /// The `runner_generation` of the runner that is being replaced.
    pub generation: u64,
    /// Why: [`RUNNER_REPLACING_UPGRADE`].
    pub reason: Vec<u8>,
    /// The agent version that stops; `?` when it is not known.
    pub from: Vec<u8>,
    /// The agent version that resumes; `?` when it is not known.
    pub to: Vec<u8>,
}

impl RunnerReplacingPayload {
    /// The fence of an agent upgrade from `from` to `to`.
    pub fn upgrade(generation: u64, from: &str, to: &str) -> Self {
        Self {
            generation,
            reason: RUNNER_REPLACING_UPGRADE.as_bytes().to_vec(),
            from: from.as_bytes().to_vec(),
            to: to.as_bytes().to_vec(),
        }
    }

    pub fn reason_text(&self) -> String {
        String::from_utf8_lossy(&self.reason).into_owned()
    }

    pub fn from_text(&self) -> String {
        String::from_utf8_lossy(&self.from).into_owned()
    }

    pub fn to_text(&self) -> String {
        String::from_utf8_lossy(&self.to).into_owned()
    }
}

/// Payload of [`TaskManagerMessage::RunnerReplacingAborted`].
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct RunnerReplacingAbortedPayload {
    /// The `runner_generation` of the runner whose [`RunnerReplacingPayload`]
    /// this lifts.
    pub generation: u64,
    /// Why the transition aborted: the reason code recorded with
    /// `session.upgrade.aborted`.
    pub reason: Vec<u8>,
}

impl RunnerReplacingAbortedPayload {
    pub fn new(generation: u64, reason: &str) -> Self {
        Self {
            generation,
            reason: reason.as_bytes().to_vec(),
        }
    }

    pub fn reason_text(&self) -> String {
        String::from_utf8_lossy(&self.reason).into_owned()
    }
}

/// How a runner answered [`TaskManagerMessage::PrepareUpgrade`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpgradePrepareOutcome {
    /// The runner fenced its viewers: the transition goes on.
    Fenced,
    /// The runner did not fence (input arrived before the fence, or the
    /// request could not be carried out); the detail says why.
    Aborted,
}

/// Payload of [`TaskManagerMessage::UpgradePrepared`].
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct UpgradePreparedPayload {
    /// [`UPGRADE_PREPARED_FENCED`] or [`UPGRADE_PREPARED_ABORTED`].
    pub outcome: u8,
    /// For an abort, why (`input` is the spec's reason for input before the
    /// fence); empty for a fence.
    pub detail: Vec<u8>,
}

/// [`UpgradePreparedPayload::outcome`]: the runner fenced.
pub const UPGRADE_PREPARED_FENCED: u8 = 1;
/// [`UpgradePreparedPayload::outcome`]: the runner aborted.
pub const UPGRADE_PREPARED_ABORTED: u8 = 0;

impl UpgradePreparedPayload {
    pub fn fenced() -> Self {
        Self {
            outcome: UPGRADE_PREPARED_FENCED,
            detail: Vec::new(),
        }
    }

    pub fn aborted(reason: &str) -> Self {
        Self {
            outcome: UPGRADE_PREPARED_ABORTED,
            detail: reason.as_bytes().to_vec(),
        }
    }

    /// The outcome; one this build does not know reads as an abort, never as
    /// a fence.
    pub fn outcome(&self) -> UpgradePrepareOutcome {
        if self.outcome == UPGRADE_PREPARED_FENCED {
            UpgradePrepareOutcome::Fenced
        } else {
            UpgradePrepareOutcome::Aborted
        }
    }

    pub fn detail_text(&self) -> String {
        String::from_utf8_lossy(&self.detail).into_owned()
    }
}

/// [`TaskManagerMessage::RecorderControlVerdict`]: the registration was
/// authorised and the connection is the session's recorder control route.
pub const RECORDER_CONTROL_ACCEPTED: u8 = 1;
/// [`TaskManagerMessage::RecorderControlVerdict`]: the registration was
/// refused — the connecting process is not attested to run outside every
/// sandbox, or another live recorder holds the session.
pub const RECORDER_CONTROL_REFUSED: u8 = 0;

/// Payload for [`TaskManagerMessage::RegisterRecorderControl`].
///
/// `Debug` never prints the capability.
#[derive(Clone, PartialEq, Eq, SszEncode, SszDecode)]
pub struct RegisterRecorderControlPayload {
    /// UTF-8 session id bytes.
    pub session_id: Vec<u8>,
    /// UTF-8 path of the recorder's follower session socket, or empty when
    /// the recorder serves none. Lets the task manager reach the same PTY the
    /// way an attached terminal does when the control connection is gone.
    pub session_socket: Vec<u8>,
    /// The session's [`crate::recorder_control::RecorderControlCapability`].
    pub capability: Vec<u8>,
}

impl std::fmt::Debug for RegisterRecorderControlPayload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RegisterRecorderControlPayload")
            .field("session_id", &String::from_utf8_lossy(&self.session_id))
            .field(
                "session_socket",
                &String::from_utf8_lossy(&self.session_socket),
            )
            .field(
                "capability",
                &format_args!("<{} bytes redacted>", self.capability.len()),
            )
            .finish()
    }
}

impl RegisterRecorderControlPayload {
    /// Build a payload for `session_id`, optionally announcing the
    /// recorder's follower session socket.
    pub fn new(
        session_id: &str,
        session_socket: Option<&std::path::Path>,
        capability: &crate::recorder_control::RecorderControlCapability,
    ) -> Self {
        Self {
            session_id: session_id.as_bytes().to_vec(),
            session_socket: session_socket
                .map(|path| path.to_string_lossy().into_owned().into_bytes())
                .unwrap_or_default(),
            capability: capability.as_bytes().to_vec(),
        }
    }

    /// The announced session socket, if any.
    pub fn session_socket_path(&self) -> Option<std::path::PathBuf> {
        if self.session_socket.is_empty() {
            return None;
        }
        String::from_utf8(self.session_socket.clone())
            .ok()
            .map(std::path::PathBuf::from)
    }
}

/// The only [`TaskManagerMessage::ProducerDrained`] version defined today.
pub const PRODUCER_DRAINED_VERSION_CURRENT: u8 = 1;

/// Stable structured-prompt operation carried across the launcher socket.
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct PromptOperationPayload {
    pub operation_id: Vec<u8>,
    pub prompt: Vec<u8>,
}

/// Consumer acknowledgement for one stable prompt operation.
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct PromptDeliveryAckPayload {
    pub operation_id: Vec<u8>,
    /// `1` accepted ([`PROMPT_ACK_DELIVERED`]), `0` explicitly rejected
    /// before dispatch ([`PROMPT_ACK_NOT_DELIVERED`]), `2` ambiguous after
    /// dispatch may have begun ([`PROMPT_ACK_AMBIGUOUS`]). A recorder typing at
    /// the prompt boundary also sends `3` ([`PROMPT_ACK_PROCESSED`]) after a
    /// `1`, when the agent started the turn the prompt submitted, and `4`
    /// ([`PROMPT_ACK_UNCONFIRMED`]) instead of `1` when it could not confirm
    /// the submit. A receiver that predates a value takes it as ambiguous.
    pub accepted: u8,
    pub detail: Vec<u8>,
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

/// Payload of [`TaskManagerMessage::EventsAcknowledged`].
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct EventsAcknowledgedPayload {
    /// The highest producer sequence number whose event the daemon has
    /// appended to the session's `events.ahr` and flushed to the file.
    pub last_written_seq: u64,
}

/// The sequence number of a delivery-acknowledgements request
/// ([`SessionEventSeqPayload::delivery_acknowledgements_request`]): 0, as for
/// the usage-timing and runner-report carriers and for the same reason. A
/// daemon that predates carriers drops the frame unread as a duplicate; one
/// that has them and predates this request cannot decode its body (no
/// `SessionEvent` begins with [`DELIVERY_ACKNOWLEDGEMENTS_REQUEST_MARKER`]'s
/// selector) and drops the frame. Neither consumes a sequence number, and
/// neither ever sends [`TaskManagerMessage::EventsAcknowledged`].
pub const DELIVERY_ACKNOWLEDGEMENTS_REQUEST_SEQ: u64 = 0;

/// The body of a delivery-acknowledgements request. Its first byte, `0xff`,
/// is no SSZ union selector `SessionEvent` uses, so a reader that decodes it
/// as an event fails and drops it rather than storing anything.
pub const DELIVERY_ACKNOWLEDGEMENTS_REQUEST_MARKER: &[u8] = b"\xffah-delivery-acknowledgements-v1";

/// The sequence number of a boundary-prompts offer
/// ([`SessionEventSeqPayload::boundary_prompts_offer`]): 0, as for the
/// delivery-acknowledgements request and for the same reason. A daemon that
/// predates the offer drops the frame (unread as a duplicate, or undecodable
/// as an event), so it never sends a recorder a prompt operation.
pub const BOUNDARY_PROMPTS_OFFER_SEQ: u64 = 0;

/// The body of a boundary-prompts offer. Its first byte, `0xff`, is no SSZ
/// union selector `SessionEvent` uses, so a reader that decodes it as an event
/// fails and drops it rather than storing anything.
pub const BOUNDARY_PROMPTS_OFFER_MARKER: &[u8] = b"\xffah-boundary-prompts-v1";

/// [`PromptDeliveryAckPayload::accepted`] from a recorder typing at the
/// prompt boundary (`specs/Session-Lifecycle.md` § Unified Delivery): the
/// prompt was never pasted, so it can be sent again.
pub const PROMPT_ACK_NOT_DELIVERED: u8 = 0;
/// [`PromptDeliveryAckPayload::accepted`]: the prompt was submitted, as a turn
/// of its own (or, from a structured consumer, accepted as a new turn).
pub const PROMPT_ACK_DELIVERED: u8 = 1;
/// [`PromptDeliveryAckPayload::accepted`]: the outcome is ambiguous (pasted,
/// and its submit key could not be written), so it is never retried blindly.
pub const PROMPT_ACK_AMBIGUOUS: u8 = 2;
/// [`PromptDeliveryAckPayload::accepted`]: a second answer for a delivered
/// prompt, sent by a recorder when the agent started the turn it submitted.
pub const PROMPT_ACK_PROCESSED: u8 = 3;
/// [`PromptDeliveryAckPayload::accepted`] from a recorder typing at the
/// prompt boundary: the prompt was pasted and its submit key written, and the
/// screen could not show whether the composer emptied. Nothing says it is
/// still there, so it is not ambiguous; nothing confirms it was submitted, so
/// it is not delivered.
pub const PROMPT_ACK_UNCONFIRMED: u8 = 4;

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

/// The sequence number of a usage-timing carrier frame
/// ([`SessionEventSeqPayload::usage_timing_carrier`]). No event is ever
/// numbered 0 (a producer's numbering starts at 1), and every reader drops a
/// `SessionEventSeq` frame whose number is at or below the last it accepted
/// before decoding it, so a reader that predates the carrier drops it unread,
/// consuming no sequence number (no gap in the upload numbering, which the
/// hub requires to run on). A reader of this build folds it into the usage
/// record that follows (`ah_rest_api_contract::UsageTimingFold`).
pub const USAGE_TIMING_CARRIER_SEQ: u64 = 0;

/// The sequence number of a runner-report carrier frame
/// ([`SessionEventSeqPayload::runner_report_carrier`];
/// `specs/Agent-Session-Supervision.md` §3.3, operator decision 2026-11-25):
/// 0, as for the usage-timing carrier and for the same reason. A reader that
/// predates the usage-timing carrier drops the frame unread; one that has it
/// and not this carrier cannot decode the event and drops the frame; neither
/// consumes a sequence number. This daemon stores the report it carries and
/// never writes, uploads or publishes it.
pub const RUNNER_REPORT_CARRIER_SEQ: u64 = 0;

impl SessionEventSeqPayload {
    /// The frame that carries `event`'s first-usage time just before it
    /// (`specs/LLM-Request-Capture.md` LRC-AREQ2 "Spending rate"): `None`
    /// unless `event` is a usage record that knows its time. It is numbered
    /// [`USAGE_TIMING_CARRIER_SEQ`], never the record's own number.
    pub fn usage_timing_carrier(event: &SessionEvent) -> Option<Self> {
        event
            .usage_timing_carrier()
            .map(|carrier| Self::new(USAGE_TIMING_CARRIER_SEQ, &carrier))
    }

    /// Whether this frame is a carrier: a usage-timing carrier
    /// ([`USAGE_TIMING_CARRIER_SEQ`]) or a runner-report carrier
    /// ([`RUNNER_REPORT_CARRIER_SEQ`]), which share the number 0. A reader
    /// tells them apart by the event it decodes.
    pub fn is_usage_timing_carrier(&self) -> bool {
        self.seq == USAGE_TIMING_CARRIER_SEQ
    }

    /// The carrier of a runner's report (`report_json`, the JSON of
    /// `ah_domain_types::session_supervision::RunnerReport`) made at
    /// `timestamp_ms` (`specs/Agent-Session-Supervision.md` §3.3): a
    /// `SessionEvent::RunnerReport` numbered [`RUNNER_REPORT_CARRIER_SEQ`].
    pub fn runner_report_carrier(report_json: &str, timestamp_ms: u64) -> Self {
        Self::new(
            RUNNER_REPORT_CARRIER_SEQ,
            &SessionEvent::RunnerReport(ah_rest_api_contract::SessionRunnerReportEvent {
                report_json: report_json.as_bytes().to_vec(),
                timestamp: timestamp_ms,
            }),
        )
    }

    /// The frame a producer sends right after registering to ask the daemon
    /// for [`TaskManagerMessage::EventsAcknowledged`] on this connection
    /// (numbered [`DELIVERY_ACKNOWLEDGEMENTS_REQUEST_SEQ`]).
    pub fn delivery_acknowledgements_request() -> Self {
        Self {
            seq: DELIVERY_ACKNOWLEDGEMENTS_REQUEST_SEQ,
            event_bytes: DELIVERY_ACKNOWLEDGEMENTS_REQUEST_MARKER.to_vec(),
        }
    }

    /// Whether this frame is [`Self::delivery_acknowledgements_request`].
    pub fn is_delivery_acknowledgements_request(&self) -> bool {
        self.seq == DELIVERY_ACKNOWLEDGEMENTS_REQUEST_SEQ
            && self.event_bytes == DELIVERY_ACKNOWLEDGEMENTS_REQUEST_MARKER
    }

    /// The frame a PTY recorder sends on its control connection, right after
    /// it was accepted, to say that it takes
    /// [`TaskManagerMessage::SendPromptOperation`] and types the prompt at the
    /// agent's prompt boundary, answering with
    /// [`TaskManagerMessage::PromptDeliveryAck`]
    /// (`specs/Session-Lifecycle.md` § Unified Delivery, "Recorders that
    /// predate it").
    pub fn boundary_prompts_offer() -> Self {
        Self {
            seq: BOUNDARY_PROMPTS_OFFER_SEQ,
            event_bytes: BOUNDARY_PROMPTS_OFFER_MARKER.to_vec(),
        }
    }

    /// Whether this frame is [`Self::boundary_prompts_offer`].
    pub fn is_boundary_prompts_offer(&self) -> bool {
        self.seq == BOUNDARY_PROMPTS_OFFER_SEQ && self.event_bytes == BOUNDARY_PROMPTS_OFFER_MARKER
    }

    /// Wrap a typed `SessionEvent` with a sequence number.
    pub fn new(seq: u64, event: &SessionEvent) -> Self {
        Self {
            seq,
            event_bytes: event.as_ssz_bytes(),
        }
    }

    /// Decode the inner `SessionEvent`. Returns an SSZ decode error on
    /// failure. A frame from a build that carried the awaiting-input kind in the
    /// park is not read here: use [`Self::decode_events`].
    pub fn decode_event(&self) -> Result<SessionEvent, ssz::DecodeError> {
        <SessionEvent as Decode>::from_ssz_bytes(&self.event_bytes)
    }

    /// Decode the events the frame carries, in order. A frame from a build that
    /// encoded the awaiting-input kind as a third field of the park (commit
    /// d1cc792b and the builds of its window) decodes into the park and its
    /// kind, so a mixed fleet keeps the park it would otherwise drop. Likewise
    /// a commit attribution of build 9825f3f6, which carried the patch id
    /// inside the commit event, decodes into the commit and its patch id
    /// (`specs/Live-Upgrades.md` LU-AREQ7; `specs/Session-Events.md` § Wire
    /// compatibility).
    pub fn decode_events(&self) -> Result<Vec<SessionEvent>, ssz::DecodeError> {
        match <SessionEvent as Decode>::from_ssz_bytes(&self.event_bytes) {
            Ok(event) => Ok(vec![event]),
            Err(error) => legacy_awaiting_input(&self.event_bytes)
                .or_else(|| legacy_commit_with_patch_id(&self.event_bytes))
                .ok_or(error),
        }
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
        Self::read_from_bounded(reader, MAX_TASK_MANAGER_FRAME_BYTES).await
    }

    /// Decode one frame while rejecting an oversized peer declaration before
    /// allocating its payload buffer.
    pub async fn read_from_bounded<R>(reader: &mut R, max_bytes: usize) -> std::io::Result<Self>
    where
        R: AsyncReadExt + Unpin,
    {
        let mut len_buf = [0u8; 4];
        reader.read_exact(&mut len_buf).await?;
        let len = u32::from_le_bytes(len_buf) as usize;
        if len > max_bytes {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("task-manager frame length {len} exceeds maximum {max_bytes}"),
            ));
        }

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
        let payload = self.as_ssz_bytes();
        if payload.len() > MAX_TASK_MANAGER_FRAME_BYTES {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!(
                    "task-manager frame length {} exceeds maximum {}",
                    payload.len(),
                    MAX_TASK_MANAGER_FRAME_BYTES
                ),
            ));
        }
        writer.write_all(&(payload.len() as u32).to_le_bytes()).await?;
        writer.write_all(&payload).await
    }
}

/// Close a task-manager producer stream so that *every* supported transport
/// reaches the task manager's terminal publication barrier.
///
/// The steps are ordered so the barrier is unambiguous on both a modern and a
/// legacy peer:
///
/// 1. flush every buffered event — the barrier must come strictly after the
///    final status frame, or the task manager would publish a stale status;
/// 2. announce [`TaskManagerMessage::ProducerDrained`], the portable barrier a
///    modern task manager acts on;
/// 3. flush again so the frame is on the wire before we stop writing;
/// 4. attempt the transport half-close, which is the *only* barrier a task
///    manager predating [`TaskManagerMessage::ProducerDrained`] understands. On
///    Unix domain sockets this is a real `shutdown(SHUT_WR)`. On Windows named
///    pipes tokio implements `poll_shutdown` as a plain flush, so it is a no-op
///    for EOF purposes — which is precisely why step 2 exists.
///
/// Sending both is safe: the task manager stops reading at whichever barrier it
/// sees first, so the terminal status is published exactly once.
pub async fn finish_producer_stream<W>(writer: &mut W) -> std::io::Result<()>
where
    W: AsyncWriteExt + Unpin,
{
    writer.flush().await?;
    TaskManagerMessage::ProducerDrained(PRODUCER_DRAINED_VERSION_CURRENT)
        .write_to(writer)
        .await?;
    writer.flush().await?;
    writer.shutdown().await
}

/// Return the configured base directory for Agent Harbor IPC endpoints.
///
/// `AH_SOCKET_DIR` takes precedence. Otherwise this uses `XDG_RUNTIME_DIR/ah`
/// on Linux, `TMPDIR/ah` on macOS, and the platform temporary directory on
/// Windows. The directory is created if necessary and, on Unix, its permissions
/// are tightened to `0700` on a best-effort basis.
pub fn socket_dir() -> std::path::PathBuf {
    let base_dir = configured_socket_dir();

    ensure_socket_dir(&base_dir);

    base_dir
}

/// The directory runners write their manifests to by default
/// (`specs/Daemon-Hot-Upgrades.md` § Session Runner Manifest:
/// `${XDG_RUNTIME_DIR}/ah/runners`, `AH_SOCKET_DIR` overriding the base),
/// without creating it.
pub fn runner_manifests_dir() -> std::path::PathBuf {
    configured_socket_dir().join("runners")
}

/// The file name of `session_id`'s runner manifest in
/// [`runner_manifests_dir`]: the id with every byte outside
/// `[A-Za-z0-9_-]` written `%XX`: an id with a `/` stays one file, no id
/// names a hidden file or a parent, and with every `.` encoded no manifest
/// name (`<id>.json`) is another session's agent file (`<id>.agent.json`).
pub fn runner_manifest_file_name(session_id: &str) -> String {
    let mut name = String::with_capacity(session_id.len() + 5);
    for byte in session_id.bytes() {
        let plain = byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-');
        if plain {
            name.push(char::from(byte));
        } else {
            name.push_str(&format!("%{byte:02X}"));
        }
    }
    name.push_str(".json");
    name
}

/// The file name of the manifest of `session_id`'s runner of `generation`
/// (`{id}.{generation}.json`, the id encoded as in
/// [`runner_manifest_file_name`]). A numeric part cannot be `agent`, so no
/// generation's manifest is the session's agent file.
pub fn runner_generation_manifest_file_name(session_id: &str, generation: u64) -> String {
    let first = runner_manifest_file_name(session_id);
    let stem = first.strip_suffix(".json").unwrap_or(&first);
    format!("{stem}.{generation}.json")
}

/// The transient user service the runner of `session_id`'s `generation` is
/// started as: `ah-runner-<session id>-<generation>` (`specs/Live-Upgrades.md`
/// § Who starts the runner, rule 1). The generation is part of the name
/// because the old and the new runner of one session run side by side during
/// a hand-over; a runner that adopts no predecessor is generation 1.
pub fn runner_unit_name(session_id: &str, generation: u64) -> String {
    format!("ah-runner-{session_id}-{generation}")
}

/// Whether `session_id` can be part of a unit name as it is: ASCII letters,
/// digits, `-`, `_` and `.`, short enough that [`runner_unit_name`] with its
/// `.service` suffix stays under systemd's 255-byte limit
/// (<https://www.freedesktop.org/software/systemd/man/latest/systemd.unit.html#Description>).
pub fn session_id_names_a_unit(session_id: &str) -> bool {
    !session_id.is_empty()
        && session_id.len() <= 200
        && session_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
}

/// The log a runner of `session_id` started as a unit appends its output to,
/// in the runners directory `run_dir`: `<encoded id>.runner.log`, shared by
/// every generation of the session.
pub fn runner_log_path(run_dir: &std::path::Path, session_id: &str) -> std::path::PathBuf {
    let manifest = runner_manifest_file_name(session_id);
    let stem = manifest.strip_suffix(".json").unwrap_or(&manifest);
    run_dir.join(format!("{stem}.runner.log"))
}

/// `session_id`'s agent file: `{session_id}.agent.json` in
/// [`runner_manifests_dir`], wherever its manifest is, so a daemon finds it
/// by the session id alone (`specs/Live-Upgrades.md` § Detecting a pending
/// upgrade).
pub fn runner_agent_file(session_id: &str) -> std::path::PathBuf {
    runner_agent_file_for_manifest(
        &runner_manifests_dir().join(runner_manifest_file_name(session_id)),
    )
}

/// The agent file beside the runner manifest at `manifest`
/// (`{session_id}.agent.json`, `specs/Live-Upgrades.md` § Detecting a pending
/// upgrade).
pub fn runner_agent_file_for_manifest(manifest: &std::path::Path) -> std::path::PathBuf {
    let stem = manifest
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    manifest.with_file_name(format!("{stem}.agent.json"))
}

/// Resolve the configured socket directory without creating or modifying it.
///
/// Scoped socket allocation needs this side-effect-free form so it can decide
/// whether the complete eventual path fits before touching a long preferred
/// directory or selecting its fallback.
fn configured_socket_dir() -> std::path::PathBuf {
    // Prefer explicit override for tests or custom deployments
    match std::env::var_os("AH_SOCKET_DIR") {
        Some(dir) => std::path::PathBuf::from(dir),
        None => platform_runtime_base().join("ah"),
    }
}

/// The platform directory the default socket directories sit in, without the
/// application name: `XDG_RUNTIME_DIR` (else `/tmp`) on Linux, `TMPDIR` (else
/// `/private/tmp`) on macOS, the temporary directory on Windows and `/tmp` on
/// other Unix-like systems. The release directory is its `ah/`, a dev-mode
/// worktree's task-manager socket directory its `ah-dev/<checkout>/`
/// (`specs/Local-State-Channels.md` § State roots).
fn platform_runtime_base() -> std::path::PathBuf {
    if cfg!(target_os = "linux") {
        std::env::var_os("XDG_RUNTIME_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from("/tmp"))
    } else if cfg!(target_os = "macos") {
        std::env::var_os("TMPDIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from("/private/tmp"))
    } else if cfg!(windows) {
        // Windows: keep a temp base for generated IPC identifiers.
        std::env::temp_dir()
    } else {
        std::path::PathBuf::from("/tmp")
    }
}

#[cfg(unix)]
const PORTABLE_UNIX_SOCKET_PATH_LIMIT: usize = 100;

/// Number of random ASCII characters in a [`ScopedSocketPath`] directory.
///
/// This is deliberately fixed here instead of relying on `tempfile`'s default:
/// the complete worst-case path budget and the generated path must not drift
/// apart if that dependency changes its default random-name length.
const SCOPED_SOCKET_RANDOM_CHARS: usize = 12;

/// A complete IPC endpoint path inside a unique, automatically cleaned-up directory.
///
/// Constructing the directory and final socket path together ensures the
/// conservative Unix pathname budget includes both the random directory name
/// and the socket filename. The directory remains alive until this value is
/// dropped, allowing concurrent users to request the same prefix without
/// sharing a socket path.
///
/// On Unix, path lengths are measured in raw pathname bytes. A preferred
/// `AH_SOCKET_DIR` or platform runtime directory is retained when the complete
/// generated path is shorter than the 100-byte portable bound. Otherwise, the
/// private directory is allocated directly beneath canonical `/tmp`.
/// Every component of the absolute base path must be a real directory owned by
/// root or the effective user. Group- or world-writable components are accepted
/// only when sticky, preserving the canonical `/tmp` case without trusting a
/// non-sticky writable ancestor. An effective-user-owned final base is
/// tightened to mode `0700` unless it is a shared sticky directory. The
/// generated child directory is always mode `0700`. Current-directory
/// components are normalized away; parent-directory components are rejected so
/// validation and later creation traverse the same lexical path.
///
/// These checks exclude substitution by other Unix users after validation.
/// Processes running as root or with the same effective user ID remain inside
/// the allocator's trust boundary.
///
/// This value allocates the directory and exposes the path; it does not bind an
/// IPC listener. Keep it alive until the listener has shut down. Dropping it
/// removes the private directory and any endpoint within it.
#[derive(Debug)]
#[must_use = "dropping the scoped socket path removes its directory"]
pub struct ScopedSocketPath {
    _temp_dir: tempfile::TempDir,
    socket_path: std::path::PathBuf,
}

impl ScopedSocketPath {
    /// Allocate a collision-resistant scoped path for `socket_file_name`.
    ///
    /// Both arguments must be single path components. On Unix, the preferred
    /// socket directory is used only when the complete generated path is below
    /// the portable limit; otherwise a short owner-only directory under `/tmp`
    /// is used.
    ///
    /// # Errors
    ///
    /// Returns an error when either argument is empty, contains an embedded NUL,
    /// or is not a single path component. Allocation also fails when the chosen
    /// base cannot be created or secured, contains a symlink or untrusted
    /// directory component, or the complete generated path cannot satisfy the
    /// portable Unix bound.
    pub fn new(directory_prefix: &str, socket_file_name: &str) -> std::io::Result<Self> {
        validate_socket_path_component(directory_prefix, "socket directory prefix")?;
        validate_socket_path_component(socket_file_name, "socket file name")?;

        let worst_case_relative_path =
            scoped_socket_relative_path(directory_prefix, socket_file_name);
        let base_dir = scoped_socket_base_dir(&worst_case_relative_path)?;

        #[cfg(unix)]
        {
            let worst_case_path = base_dir.join(&worst_case_relative_path);
            let worst_case_path_len = unix_socket_path_len(&worst_case_path);
            if worst_case_path_len >= PORTABLE_UNIX_SOCKET_PATH_LIMIT {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!(
                        "scoped socket path exceeds the portable Unix pathname limit: {} bytes",
                        worst_case_path_len
                    ),
                ));
            }
        }

        let temp_dir =
            create_scoped_socket_temp_dir(&base_dir, directory_prefix, SCOPED_SOCKET_RANDOM_CHARS)?;
        let socket_path = temp_dir.path().join(socket_file_name);

        #[cfg(unix)]
        if unix_socket_path_len(&socket_path) >= PORTABLE_UNIX_SOCKET_PATH_LIMIT {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!(
                    "allocated scoped socket path exceeds the portable Unix pathname limit: {} bytes",
                    unix_socket_path_len(&socket_path)
                ),
            ));
        }

        Ok(Self {
            _temp_dir: temp_dir,
            socket_path,
        })
    }

    /// Return the complete path at which the caller should bind its endpoint.
    ///
    /// The returned path is owned by this value and is removed when this value
    /// is dropped.
    pub fn path(&self) -> &std::path::Path {
        &self.socket_path
    }
}

// `relative_path` is consumed only by the `#[cfg(unix)]` arm below, which
// nests the socket under it; the non-unix arm uses the base directly. Naming
// it `_relative_path` would be wrong -- it IS used on unix -- so silence the
// warning only where the parameter is genuinely dead. `prek` runs clippy with
// `-D warnings`, so an unused parameter fails the lint gate on Windows.
#[cfg_attr(not(unix), allow(unused_variables))]
fn scoped_socket_base_dir(relative_path: &std::path::Path) -> std::io::Result<std::path::PathBuf> {
    let configured_base = configured_socket_dir();
    let preferred_base = absolute_scoped_socket_base(&configured_base)?;

    #[cfg(unix)]
    let selected_base = {
        let preferred_candidate = preferred_base.join(relative_path);
        if unix_socket_path_len(&preferred_candidate) < PORTABLE_UNIX_SOCKET_PATH_LIMIT {
            preferred_base
        } else {
            // A scoped socket already has a collision-resistant private child.
            // Creating that child directly below the canonical system temp
            // directory avoids the predictable shared fallback parent used by
            // stable, discoverable sockets and its pre-creation/symlink risks.
            std::fs::canonicalize("/tmp")?
        }
    };

    #[cfg(not(unix))]
    let selected_base = preferred_base;

    validate_scoped_socket_base(&selected_base)?;
    Ok(selected_base)
}

/// Return the lexical absolute path that allocation and validation will both use.
fn absolute_scoped_socket_base(
    configured_base: &std::path::Path,
) -> std::io::Result<std::path::PathBuf> {
    if configured_base.as_os_str().is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "configured socket directory must not be empty",
        ));
    }

    // `tempfile::Builder::tempdir_in` turns relative bases into absolute paths
    // before returning them. Budget that same representation so a relative
    // AH_SOCKET_DIR cannot hide the current-directory prefix from the limit.
    let absolute = if configured_base.is_absolute() {
        configured_base.to_path_buf()
    } else {
        std::env::current_dir()?.join(configured_base)
    };

    #[cfg(unix)]
    {
        normalize_absolute_scoped_socket_base_unix(&absolute)
    }

    #[cfg(not(unix))]
    {
        Ok(absolute)
    }
}

#[cfg(unix)]
fn normalize_absolute_scoped_socket_base_unix(
    absolute: &std::path::Path,
) -> std::io::Result<std::path::PathBuf> {
    let mut normalized = std::path::PathBuf::new();

    for component in absolute.components() {
        match component {
            std::path::Component::Prefix(_) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!(
                        "scoped socket base has an invalid Unix prefix: {}",
                        absolute.display()
                    ),
                ));
            }
            std::path::Component::RootDir | std::path::Component::Normal(_) => {
                normalized.push(component.as_os_str());
            }
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!(
                        "scoped socket base must not contain a parent-directory component: {}",
                        absolute.display()
                    ),
                ));
            }
        }
    }

    if !normalized.is_absolute() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("scoped socket base is not absolute: {}", absolute.display()),
        ));
    }

    #[cfg(target_os = "macos")]
    let normalized = {
        if let Ok(rest) = normalized.strip_prefix("/tmp") {
            std::path::Path::new("/private/tmp").join(rest)
        } else if let Ok(rest) = normalized.strip_prefix("/var") {
            std::path::Path::new("/private/var").join(rest)
        } else if let Ok(rest) = normalized.strip_prefix("/etc") {
            std::path::Path::new("/private/etc").join(rest)
        } else {
            normalized
        }
    };

    Ok(normalized)
}

fn create_scoped_socket_temp_dir(
    base_dir: &std::path::Path,
    directory_prefix: &str,
    random_chars: usize,
) -> std::io::Result<tempfile::TempDir> {
    let mut builder = tempfile::Builder::new();
    builder.prefix(directory_prefix).rand_bytes(random_chars);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    builder.tempdir_in(base_dir)
}

fn validate_scoped_socket_base(base_dir: &std::path::Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        validate_scoped_socket_base_unix(base_dir)
    }

    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(base_dir)
    }
}

#[cfg(unix)]
fn validate_scoped_socket_base_unix(base_dir: &std::path::Path) -> std::io::Result<()> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    if !base_dir.is_absolute() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("scoped socket base is not absolute: {}", base_dir.display()),
        ));
    }

    let effective_uid = unsafe { libc::geteuid() };
    let mut current = std::path::PathBuf::new();
    let mut final_metadata = None;

    // Validate top-down. Once a component passes, its ownership and mode stop
    // any uid other than root or our effective uid from replacing the next
    // entry during later pathname lookups. Sticky writable directories protect
    // root/euid-owned entries; non-writable directories deny replacement
    // outright. Root and processes sharing our effective uid are the explicit
    // trust boundary, so this does not claim protection from either.
    for component in base_dir.components() {
        match component {
            std::path::Component::Prefix(_) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!(
                        "scoped socket base has an invalid Unix prefix: {}",
                        base_dir.display()
                    ),
                ));
            }
            std::path::Component::ParentDir => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!(
                        "scoped socket base must not contain a parent-directory component: {}",
                        base_dir.display()
                    ),
                ));
            }
            std::path::Component::CurDir => continue,
            std::path::Component::RootDir | std::path::Component::Normal(_) => {
                current.push(component.as_os_str());
            }
        }

        let metadata = match std::fs::symlink_metadata(&current) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                create_and_validate_scoped_socket_directory(&current, effective_uid)?
            }
            Err(error) => return Err(error),
        };
        let metadata = validate_scoped_socket_directory(&current, metadata, effective_uid)?;
        final_metadata = Some(metadata);
    }

    let metadata = final_metadata.ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "scoped socket base has no directory components",
        )
    })?;

    // Tighten only the final directory when the effective user owns it; trusted
    // root-owned ancestors are never modified by a non-root process. A writable
    // sticky final directory intentionally retains shared-temp semantics.
    if metadata.uid() == effective_uid && !is_shared_sticky_directory(&metadata) {
        std::fs::set_permissions(base_dir, std::fs::Permissions::from_mode(0o700))?;
        let verified = validate_scoped_socket_directory(
            base_dir,
            std::fs::symlink_metadata(base_dir)?,
            effective_uid,
        )?;
        if verified.permissions().mode() & 0o077 != 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!(
                    "scoped socket base could not be made owner-only: {}",
                    base_dir.display()
                ),
            ));
        }
    }

    Ok(())
}

#[cfg(unix)]
fn create_and_validate_scoped_socket_directory(
    path: &std::path::Path,
    effective_uid: u32,
) -> std::io::Result<std::fs::Metadata> {
    use std::os::unix::fs::DirBuilderExt;

    let mut builder = std::fs::DirBuilder::new();
    builder.mode(0o700);
    match builder.create(path) {
        Ok(()) => {}
        // Another process may have won creation. Treat the winner exactly like
        // any pre-existing component: inspect the directory entry itself and
        // apply every ownership and mode check before continuing.
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }

    let metadata = std::fs::symlink_metadata(path)?;
    validate_scoped_socket_directory(path, metadata, effective_uid)
}

#[cfg(unix)]
fn validate_scoped_socket_directory(
    path: &std::path::Path,
    metadata: std::fs::Metadata,
    effective_uid: u32,
) -> std::io::Result<std::fs::Metadata> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    if !metadata.file_type().is_dir() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!(
                "scoped socket path component is not a real directory: {}",
                path.display()
            ),
        ));
    }

    let owner = metadata.uid();
    if owner != 0 && owner != effective_uid && !owner_is_unmapped_in_this_user_namespace(owner) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!(
                "scoped socket path component is not owned by root or the current user: {}",
                path.display()
            ),
        ));
    }

    let mode = metadata.permissions().mode();
    if mode & 0o022 != 0 && mode & 0o1000 == 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!(
                "scoped socket path component is writable without the sticky bit: {}",
                path.display()
            ),
        ));
    }

    Ok(metadata)
}

/// Whether `owner`, as `stat` reports it in this process's user namespace,
/// stands for a uid the namespace does not map.
///
/// The kernel reports every unmapped owner as the overflow uid
/// (`/proc/sys/kernel/overflowuid`, normally 65534). Every Agent Harbor
/// sandbox maps exactly the caller's uid (`ah sandbox`: `uid_map = "<uid>
/// <uid> 1"`), so inside one `/`, `/run`, `/var/tmp` and every other
/// host-root-owned ancestor of a socket directory read as owned by the
/// overflow uid, and refusing them refuses every socket path.
///
/// Treating such an owner like root is safe for what the ownership check is
/// for — that nobody but root and this user can rename or replace a path
/// component between validation and use: no process in this namespace can
/// act as an unmapped uid (it can only take uids the map names, and the
/// sandbox runs with `NO_NEW_PRIVS`, so not through a setuid binary either).
/// The owner can only act from outside the namespace, where the same check
/// applies to the host's own processes. The one owner this cannot tell apart
/// from host root is another *host* user owning an ancestor of this user's
/// socket directory, which the caller's host-side launch would already have
/// refused. Outside a user namespace the overflow uid is mapped — the
/// initial map is `0 0 4294967295` — so a directory really owned by `nobody`
/// is still refused there. Fails closed when the map cannot be read.
#[cfg(unix)]
fn owner_is_unmapped_in_this_user_namespace(owner: u32) -> bool {
    #[cfg(target_os = "linux")]
    {
        let overflow_uid = std::fs::read_to_string("/proc/sys/kernel/overflowuid")
            .ok()
            .and_then(|value| value.trim().parse::<u32>().ok())
            .unwrap_or(65534);
        match std::fs::read_to_string("/proc/self/uid_map") {
            Ok(uid_map) => owner_is_unmapped(owner, &uid_map, overflow_uid),
            Err(_) => false,
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = owner;
        false
    }
}

/// [`owner_is_unmapped_in_this_user_namespace`] for a given `uid_map`
/// (`/proc/self/uid_map`: `<inside> <outside> <count>` per line).
///
/// `cfg(unix)` alone made this dead code on macOS -- its only caller is inside
/// the `target_os = "linux"` arm above -- which `-D warnings` turned into a
/// clippy failure for the whole `ah-core` lib on every Darwin host. The
/// function itself is pure string parsing, and its test is worth running
/// everywhere, so `test` stays in the predicate rather than the test being
/// narrowed to Linux.
#[cfg(any(target_os = "linux", test))]
fn owner_is_unmapped(owner: u32, uid_map: &str, overflow_uid: u32) -> bool {
    if owner != overflow_uid {
        return false;
    }
    let mut ranges = Vec::new();
    for line in uid_map.lines().filter(|line| !line.trim().is_empty()) {
        let fields: Vec<u64> =
            line.split_whitespace().filter_map(|field| field.parse().ok()).collect();
        let [inside, _outside, count] = fields[..] else {
            // A map this process cannot read is not evidence of anything.
            return false;
        };
        ranges.push((inside, count));
    }
    !ranges.is_empty()
        && !ranges
            .iter()
            .any(|(inside, count)| (*inside..inside + count).contains(&u64::from(owner)))
}

#[cfg(unix)]
fn is_shared_sticky_directory(metadata: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;

    let mode = metadata.permissions().mode();
    mode & 0o022 != 0 && mode & 0o1000 != 0
}

/// Build a Unix-domain-socket path for `file_name` that fits the conservative
/// cross-platform socket path budget.
///
/// `AH_SOCKET_DIR` and platform runtime dirs are still preferred when the final
/// path fits. When they are too deep, the socket is relocated to a short
/// per-user/per-base fallback under `/tmp` so tests and nested daemons can bind
/// sockets even when their checkout or harness temp roots are long. On Unix,
/// configured bases are made absolute, current-directory components are
/// normalized, and parent-directory components are rejected. Selected bases
/// receive top-down component, ownership, and mode validation. A shared sticky
/// preferred base is relocated so the predictable endpoint lives in the
/// owner-only deterministic fallback. That fallback is hardened and
/// revalidated. Invalid names, an overlong fallback, or an unsafe selected base
/// fail closed at bind/connect rather than being followed.
pub fn portable_socket_path(file_name: &str) -> std::path::PathBuf {
    portable_socket_path_in(&configured_socket_dir(), file_name)
}

/// [`portable_socket_path`] under an explicit preferred base directory instead
/// of the one the process environment configures (`AH_SOCKET_DIR`, the
/// platform runtime directory).
///
/// A component that owns its IPC endpoints -- the REST server's task executor,
/// for one -- takes its base this way so that what it binds does not depend on
/// process-wide environment another component (or a concurrently running test)
/// may change. The base receives exactly the validation, relocation and
/// fail-closed treatment [`portable_socket_path`] gives the configured one.
pub fn portable_socket_path_in(base_dir: &std::path::Path, file_name: &str) -> std::path::PathBuf {
    #[cfg(unix)]
    if let Err(error) = validate_socket_path_component(file_name, "socket file name") {
        tracing::warn!(%error, "Refusing invalid portable socket file name");
        return fail_closed_portable_socket_path_unix();
    }

    let relative_path = std::path::Path::new(file_name);
    portable_socket_base_dir(base_dir, relative_path).join(relative_path)
}

// `relative_path` is consumed only by the `#[cfg(unix)]` arm below, which
// nests the socket under it; the non-unix arm uses the base directly. Naming
// it `_relative_path` would be wrong -- it IS used on unix -- so silence the
// warning only where the parameter is genuinely dead. `prek` runs clippy with
// `-D warnings`, so an unused parameter fails the lint gate on Windows.
#[cfg_attr(not(unix), allow(unused_variables))]
fn portable_socket_base_dir(
    configured_base: &std::path::Path,
    relative_path: &std::path::Path,
) -> std::path::PathBuf {
    let configured_base = configured_base.to_path_buf();

    #[cfg(unix)]
    {
        let base_dir = match absolute_scoped_socket_base(&configured_base) {
            Ok(base_dir) => base_dir,
            Err(error) => {
                return reject_portable_socket_base_unix(
                    &configured_base,
                    error,
                    "configured portable socket base is invalid",
                );
            }
        };
        let candidate = base_dir.join(relative_path);
        if unix_socket_path_len(&candidate) < PORTABLE_UNIX_SOCKET_PATH_LIMIT {
            if let Err(error) = validate_scoped_socket_base_unix(&base_dir) {
                return reject_portable_socket_base_unix(
                    &base_dir,
                    error,
                    "configured portable socket base is unsafe",
                );
            }

            // A predictable socket name must not live directly in a directory
            // where unrelated users can create entries, even when sticky-bit
            // semantics make that directory safe as an ancestor. Relocate to
            // the private deterministic child used by the length fallback.
            match std::fs::symlink_metadata(&base_dir) {
                Ok(metadata) if is_shared_sticky_directory(&metadata) => {
                    return portable_socket_fallback_base_unix(&base_dir, relative_path);
                }
                Ok(_) => {}
                Err(error) => {
                    return reject_portable_socket_base_unix(
                        &base_dir,
                        error,
                        "configured portable socket base could not be revalidated",
                    );
                }
            }
            return base_dir;
        }

        portable_socket_fallback_base_unix(&base_dir, relative_path)
    }

    #[cfg(not(unix))]
    {
        ensure_socket_dir(&configured_base);
        configured_base
    }
}

fn validate_socket_path_component(component: &str, description: &str) -> std::io::Result<()> {
    let path = std::path::Path::new(component);
    if component.is_empty()
        || component.as_bytes().contains(&0)
        || path.file_name() != Some(std::ffi::OsStr::new(component))
        || path.components().count() != 1
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("{description} must be one non-empty path component"),
        ));
    }
    Ok(())
}

fn scoped_socket_relative_path(
    directory_prefix: &str,
    socket_file_name: &str,
) -> std::path::PathBuf {
    let directory_name = format!(
        "{directory_prefix}{}",
        "X".repeat(SCOPED_SOCKET_RANDOM_CHARS)
    );
    std::path::PathBuf::from(directory_name).join(socket_file_name)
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
    let tmp_base = if cfg!(target_os = "macos") {
        std::path::Path::new("/private/tmp")
    } else {
        std::path::Path::new("/tmp")
    };
    tmp_base.join(format!("ah-uds-{uid}-{base_hash:08x}"))
}

#[cfg(unix)]
fn portable_socket_fallback_base_unix(
    base_dir: &std::path::Path,
    relative_path: &std::path::Path,
) -> std::path::PathBuf {
    let fallback_dir = short_socket_dir_for_base(base_dir);
    let fallback_path = fallback_dir.join(relative_path);
    if unix_socket_path_len(&fallback_path) >= PORTABLE_UNIX_SOCKET_PATH_LIMIT {
        return reject_portable_socket_base_unix(
            &fallback_dir,
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!(
                    "portable socket fallback exceeds the pathname limit: {} bytes",
                    unix_socket_path_len(&fallback_path)
                ),
            ),
            "portable socket fallback is overlong",
        );
    }
    if let Err(error) = validate_portable_socket_fallback_dir_unix(&fallback_dir) {
        return reject_portable_socket_base_unix(
            &fallback_dir,
            error,
            "portable socket fallback is unsafe",
        );
    }
    fallback_dir
}

#[cfg(unix)]
fn reject_portable_socket_base_unix(
    rejected_base: &std::path::Path,
    error: std::io::Error,
    reason: &'static str,
) -> std::path::PathBuf {
    tracing::warn!(
        rejected_base = %rejected_base.display(),
        %error,
        "Refusing {reason}"
    );
    // This deliberately resolves through the non-directory /dev/null. Callers
    // retain an infallible path API, but bind/connect fails closed instead of
    // traversing an untrusted entry.
    std::path::PathBuf::from("/dev/null")
}

#[cfg(unix)]
fn fail_closed_portable_socket_path_unix() -> std::path::PathBuf {
    std::path::PathBuf::from("/dev/null/agent-harbor-invalid-socket")
}

#[cfg(unix)]
fn validate_portable_socket_fallback_dir_unix(
    fallback_dir: &std::path::Path,
) -> std::io::Result<()> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    validate_scoped_socket_base_unix(fallback_dir)?;

    let effective_uid = unsafe { libc::geteuid() };
    let metadata = validate_scoped_socket_directory(
        fallback_dir,
        std::fs::symlink_metadata(fallback_dir)?,
        effective_uid,
    )?;
    if metadata.uid() != effective_uid {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!(
                "portable socket fallback is not owned by the current user: {}",
                fallback_dir.display()
            ),
        ));
    }

    // Unlike canonical /tmp, this deterministic child is never intended to be
    // shared. Harden even a sticky writable instance, then inspect the entry
    // itself again so a failed or raced chmod is never treated as success.
    std::fs::set_permissions(fallback_dir, std::fs::Permissions::from_mode(0o700))?;
    let verified = validate_scoped_socket_directory(
        fallback_dir,
        std::fs::symlink_metadata(fallback_dir)?,
        effective_uid,
    )?;
    if verified.uid() != effective_uid || verified.permissions().mode() & 0o077 != 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!(
                "portable socket fallback could not be made owner-only: {}",
                fallback_dir.display()
            ),
        ));
    }

    Ok(())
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

/// The daemon PID file that owns a direct task-manager route.
///
/// `ah agent start` sets it beside `AH_TASK_MANAGER_DIRECT_SOCKET=1` when it
/// hands a recorded ACP launch the direct route to the daemon's own
/// task-manager socket. On a cold start that socket appears only once the
/// daemon the recorder is spawning has bound it, and the Harbor ACP wrapper
/// (`ah tui acp-client`) reads this file — with the daemon's instance lock and
/// the clients' spawn lock beside it — to keep waiting only while a daemon is
/// running or being started, and to fail promptly, naming the daemon, once it
/// is gone. Without it the route belongs to a caller that bound the socket
/// before spawning the wrapper (the REST executor, `LocalTaskHarness`), and a
/// missing socket means that caller is gone.
///
/// Like the route itself this is Harbor control-plane state, never the
/// delegated agent's: it is listed in
/// [`crate::agent_paths::ACP_AGENT_FORBIDDEN_ENV_KEYS`].
pub const TASK_MANAGER_DIRECT_SOCKET_DAEMON_PID_FILE_ENV: &str =
    "AH_TASK_MANAGER_DIRECT_SOCKET_DAEMON_PID_FILE";

/// Set to `1` beside [`TASK_MANAGER_DIRECT_SOCKET_DAEMON_PID_FILE_ENV`] when
/// `ah agent start`, choosing the route, could observe the state of that
/// daemon: its instance or spawn lock file existed, or a live process held its
/// PID file.
///
/// The wrapper reads its own view of that state while it waits for the socket,
/// and a view with no lock file visible is ambiguous: a sandbox may hide the
/// daemon's state directory from the wrapper, or no daemon was ever started
/// there. When the launch saw the state, the wrapper's view is the hidden one,
/// so it keeps waiting as for a daemon being started. Otherwise nothing has
/// ever run or started a daemon there, and the wrapper treats the view as no
/// daemon running or being started: it fails promptly, naming the daemon,
/// rather than wait out its whole budget (`specs/ACP.md` § "Which daemon a
/// recorded launch reports to").
///
/// Listed in [`crate::agent_paths::ACP_AGENT_FORBIDDEN_ENV_KEYS`], like the
/// PID file.
pub const TASK_MANAGER_DIRECT_SOCKET_DAEMON_OBSERVED_ENV: &str =
    "AH_TASK_MANAGER_DIRECT_SOCKET_DAEMON_OBSERVED";

/// The PID file of the daemon a recorded ACP launch reports to, handed to the
/// Harbor ACP wrapper (`ah tui acp-client`) on the daemon-client event route.
/// See [`AcpClientDaemon`].
pub const ACP_CLIENT_DAEMON_PID_FILE_ENV: &str = "AH_ACP_CLIENT_DAEMON_PID_FILE";

/// The control socket of that daemon. See [`AcpClientDaemon`].
pub const ACP_CLIENT_DAEMON_CONTROL_SOCK_ENV: &str = "AH_ACP_CLIENT_DAEMON_CONTROL_SOCK";

/// The daemon a recorded ACP launch's events go to when they take the
/// daemon-client route (`specs/ACP.md` § "Which daemon a recorded launch
/// reports to").
///
/// `ah agent start` removes `AH_HOME` and the `AH_DAEMON_*` coordinates from
/// its own environment before it starts the wrapper (its `INTERNAL_ENV_VARS`
/// scrub), so that the delegated agent cannot reach Agent Harbor's state by
/// name. The wrapper is Agent Harbor's own and must still reach the daemon its
/// launch reports to; resolved after the scrub, its discovery would name the
/// platform default daemon of whatever `HOME` the launch has instead, and
/// start one there. So `ah agent start` resolves the two coordinates before
/// the scrub and hands them to the wrapper in these two variables, which
/// carry nothing else: no `AH_HOME`, no database path. A daemon the wrapper
/// finds missing is then started by the session's recorder over the spawn
/// route that recorder advertised for this same PID file
/// (`ah_server::daemon_spawn_route`), with the recorder's own environment.
///
/// Both are Harbor control-plane state, never the delegated agent's: they are
/// listed in [`crate::agent_paths::ACP_AGENT_FORBIDDEN_ENV_KEYS`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpClientDaemon {
    /// The daemon's PID file.
    pub pid_file: std::path::PathBuf,
    /// The daemon's control socket.
    pub control_sock: std::path::PathBuf,
}

impl AcpClientDaemon {
    /// The variables this is carried in.
    pub const ENV_KEYS: [&'static str; 2] = [
        ACP_CLIENT_DAEMON_PID_FILE_ENV,
        ACP_CLIENT_DAEMON_CONTROL_SOCK_ENV,
    ];

    /// Read from a variable lookup. `None` unless both are set and non-empty:
    /// half a daemon's coordinates is not a daemon, and the caller then keeps
    /// its own discovery.
    pub fn from_vars(var: impl Fn(&str) -> Option<std::ffi::OsString>) -> Option<Self> {
        let path =
            |name: &str| var(name).filter(|value| !value.is_empty()).map(std::path::PathBuf::from);
        Some(Self {
            pid_file: path(ACP_CLIENT_DAEMON_PID_FILE_ENV)?,
            control_sock: path(ACP_CLIENT_DAEMON_CONTROL_SOCK_ENV)?,
        })
    }

    /// [`Self::from_vars`] over this process's environment.
    pub fn from_env() -> Option<Self> {
        Self::from_vars(|name| std::env::var_os(name))
    }

    /// The `(name, value)` pairs that carry it.
    pub fn env_pairs(&self) -> [(&'static str, &std::path::Path); 2] {
        [
            (ACP_CLIENT_DAEMON_PID_FILE_ENV, self.pid_file.as_path()),
            (
                ACP_CLIENT_DAEMON_CONTROL_SOCK_ENV,
                self.control_sock.as_path(),
            ),
        ]
    }
}

/// Whether two spellings name the same socket, even before it exists: the
/// directories are compared canonicalized when they exist (so a symlinked or
/// relative spelling matches), the file names as they are.
pub fn same_socket_path(a: &std::path::Path, b: &std::path::Path) -> bool {
    let normalized = |path: &std::path::Path| match (
        path.parent().and_then(|dir| dir.canonicalize().ok()),
        path.file_name(),
    ) {
        (Some(dir), Some(name)) => dir.join(name),
        _ => path.to_path_buf(),
    };
    normalized(a) == normalized(b)
}

/// Path for the shared task manager socket used by recorder ↔ task manager IPC
///
/// On Unix the first that applies: a socket in `AH_SOCKET_DIR`; else
/// `$AH_HOME/run/task-manager/task-manager.sock` ([`AhHomeTaskManagerSockets::run`]);
/// else, in a dev-mode worktree of a `dev` build, one in
/// `ah-dev/<checkout>/` ([`dev_task_manager_socket_dir`]); else the per-user
/// one in `ah/` (`specs/Local-State-Channels.md` § State roots).
///
/// A client that connects to the daemon this names tries
/// [`task_manager_socket_candidates`] instead, which adds the `AH_HOME`
/// daemon's legacy path for a daemon that predates `run/`.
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
        //
        // That name carries the user's SID ([`default_task_manager_pipe_name`]):
        // one machine-wide name let one account's daemon hold every other
        // account's task-manager endpoint, and let another account create it
        // first, while no daemon of this user held it, and receive this user's
        // recorders. `AH_TASK_MANAGER_PIPE` is a literal name, used as it is.
        let endpoint = std::env::var("AH_TASK_MANAGER_PIPE").unwrap_or_else(|_| {
            let suffix = ah_domain_types::workspace::get_worktree_suffix();
            match ah_ipc::pipe_security::current_user_sid() {
                Ok(user_sid) => default_task_manager_pipe_name(&user_sid, suffix.as_deref())
                    .unwrap_or_else(|_| unscoped_task_manager_pipe_name(suffix.as_deref())),
                // The SID of this process's own token is always readable in
                // practice. Should it not be, the name has none, and the
                // listener and the trusted clients, which need the SID for the
                // pipe's DACL and for their check of the server, fail instead.
                Err(_) => unscoped_task_manager_pipe_name(suffix.as_deref()),
            }
        });
        std::path::PathBuf::from(endpoint)
    }
    #[cfg(not(windows))]
    {
        if let Some(sockets) = ah_home_task_manager_sockets() {
            return sockets.run;
        }
        // An `AH_HOME` whose `run/` socket path does not fit: the transition
        // path alone (AD-AREQ10).
        if let Some(ah_home) = ah_home_socket_base_from(|name| std::env::var_os(name)) {
            return ah_home.join(TASK_MANAGER_SOCKET_FILE);
        }
        if std::env::var_os("AH_SOCKET_DIR").is_none() {
            if let Some(checkout) = ah_domain_types::workspace::get_worktree_suffix() {
                // Validating the base creates its missing directories
                // owner-only, as for the release `ah/` directory.
                return portable_socket_path_in(
                    &dev_task_manager_socket_dir(&checkout),
                    "task-manager.sock",
                );
            }
        }
        portable_socket_path("task-manager.sock")
    }
}

/// The default Windows task-manager pipe of the user `user_sid`:
/// `\\.\pipe\agent-harbor-task-manager.<SID>`, or
/// `\\.\pipe\agent-harbor-task-manager-<worktree suffix>.<SID>` for a dev-mode
/// worktree (`ah_ipc::pipe_security::user_scoped_pipe_name`;
/// `specs/Local-State-Channels.md` § State roots). Pipe names are one
/// machine-wide namespace, so the name carries the SID: two accounts never
/// contend for one task-manager endpoint.
pub fn default_task_manager_pipe_name(
    user_sid: &str,
    worktree_suffix: Option<&str>,
) -> std::io::Result<String> {
    let base = match worktree_suffix {
        Some(suffix) => format!("agent-harbor-task-manager-{suffix}"),
        None => "agent-harbor-task-manager".to_string(),
    };
    ah_ipc::pipe_security::user_scoped_pipe_name(
        &ah_ipc::pipe_security::sanitize_pipe_component(&base),
        user_sid,
    )
}

/// The task-manager pipe name without a SID, for a process that cannot read
/// its own ([`task_manager_socket_path`]).
#[cfg(windows)]
fn unscoped_task_manager_pipe_name(worktree_suffix: Option<&str>) -> String {
    match worktree_suffix {
        Some(suffix) => format!(r"\\.\pipe\agent-harbor-task-manager-{suffix}"),
        None => r"\\.\pipe\agent-harbor-task-manager".to_string(),
    }
}

/// The task-manager socket directory of the dev-mode worktree `checkout` (the
/// worktree suffix, `<dir>-<hash>`): `ah-dev/<checkout>/` in the platform
/// runtime base, beside the release `ah/` and never inside it
/// (`specs/Local-State-Channels.md` § State roots).
///
/// A dev-mode daemon keeps its PID file and control socket in its worktree's
/// state root, so it does not share the user's instance lock. With the
/// task-manager socket at the per-user path, such a daemon (a debug build
/// started from a dev shell) unlinked the path the user's daemon served and
/// bound its own, and every recorder started afterwards reported to it, so
/// none of those sessions reached the fleet hub (issue
/// `2026-11-17-a-daemon-started-under-another-ah-home-takes-over-the-per-user-task-manager-socket-so-new-sessions-never-reach-the-hub`).
#[cfg(not(windows))]
fn dev_task_manager_socket_dir(checkout: &str) -> std::path::PathBuf {
    platform_runtime_base().join("ah-dev").join(checkout)
}

/// The directory of an `AH_HOME` daemon's task-manager socket, below
/// `$AH_HOME` (`specs/Auto-Daemonization.md` AD-AREQ10): a leaf of its own in
/// `$AH_HOME/run/`, which also holds other runtime state
/// (`ah_domain_types::ah_run_dir`: the crash-recovery leases and the
/// recorders' background-process control sockets).
pub const AH_HOME_TASK_MANAGER_SOCKET_DIR: &str = "run/task-manager";

/// The size of `sockaddr_un.sun_path` on this platform, the terminating NUL
/// included: 104 bytes on macOS and the BSDs, 108 on Linux
/// (<https://man7.org/linux/man-pages/man7/unix.7.html>; `sys/un.h` on
/// macOS). A socket path fits when it is shorter than this.
pub const UNIX_SOCKET_PATH_SIZE: usize = if cfg!(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
)) {
    104
} else {
    108
};

/// The length in bytes a socket path has when bound, which is the absolute
/// path for a relative one (the daemon binds absolute paths).
pub fn unix_socket_bound_len(path: &std::path::Path) -> usize {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().map_or_else(|_| path.to_path_buf(), |cwd| cwd.join(path))
    };
    absolute.as_os_str().len()
}

/// Whether a Unix socket can be bound at `path` on this platform: its bound
/// length leaves room for the terminating NUL in `sun_path`
/// ([`UNIX_SOCKET_PATH_SIZE`]). The kernel never truncates such a path, but
/// a path that does not fit cannot be bound or connected to at all.
pub fn unix_socket_path_fits(path: &std::path::Path) -> bool {
    unix_socket_bound_len(path) < UNIX_SOCKET_PATH_SIZE
}

/// The error for a socket path that does not fit (`unix_socket_path_fits`),
/// naming the path and the limit.
pub fn unix_socket_path_too_long(path: &std::path::Path) -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::InvalidInput,
        format!(
            "the socket path {} is {} bytes long; a Unix socket path on this platform must be \
             shorter than {} bytes (sun_path), and it is never truncated",
            path.display(),
            unix_socket_bound_len(path),
            UNIX_SOCKET_PATH_SIZE
        ),
    )
}

/// Create `dir`, the leaf directory of an `AH_HOME` daemon's task-manager
/// socket, owner-only (`0700`), or accept it as it is when it already exists
/// as a directory this user owns with exactly mode `0700`
/// (`specs/Auto-Daemonization.md` AD-AREQ10). Anything else is refused,
/// naming the path, rather than tightened: a directory another user owns, or
/// one others can enter, may already hold a listener that is not the
/// daemon's, and a sandbox carries this directory into the workload. Its
/// parents are created as usual.
///
/// # Errors
/// The directory cannot be created, or is refused.
#[cfg(unix)]
pub fn ensure_private_socket_dir(dir: &std::path::Path) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, PermissionsExt as _};
    if let Some(parent) = dir.parent() {
        std::fs::create_dir_all(parent)?;
    }
    match std::fs::DirBuilder::new().mode(0o700).create(dir) {
        // Created here: the mode is this process's own, whatever the umask
        // took away.
        Ok(()) => std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    let metadata = std::fs::symlink_metadata(dir)?;
    // SAFETY: geteuid(2) has no preconditions and cannot fail.
    let own_uid = unsafe { libc::geteuid() };
    check_private_socket_dir(
        dir,
        metadata.file_type().is_dir(),
        metadata.uid(),
        metadata.permissions().mode(),
        own_uid,
    )
}

/// The decision of [`ensure_private_socket_dir`] about an existing entry.
#[cfg(unix)]
pub fn check_private_socket_dir(
    dir: &std::path::Path,
    is_dir: bool,
    owner: u32,
    mode: u32,
    own_uid: u32,
) -> std::io::Result<()> {
    let refuse = |why: String| {
        Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!(
                "refusing the task-manager socket directory {}: {why}; remove it or fix it, \
                 and the daemon creates it owner-only",
                dir.display()
            ),
        ))
    };
    if !is_dir {
        return refuse("it is not a directory (a symbolic link or another file)".to_string());
    }
    if owner != own_uid {
        return refuse(format!(
            "it is owned by uid {owner}, not this user (uid {own_uid})"
        ));
    }
    if mode & 0o7777 != 0o700 {
        return refuse(format!("its mode is {:o}, not 700", mode & 0o7777));
    }
    Ok(())
}

/// Make `dir`, a directory a socket is bound in, this user's own and
/// owner-only, or refuse it (`specs/Local-State-Channels.md` § Endpoint
/// ownership):
///
/// - a missing `dir` is created with `mkdir(2)` mode `0700` (its parents as
///   [`std::fs::create_dir_all`] creates them);
/// - the entry itself is opened without following a symbolic link
///   (`O_NOFOLLOW | O_DIRECTORY`) and refused unless it is a real directory
///   owned by this process's effective uid: a link may point anywhere, and
///   another account's directory lets its owner put its own socket where this
///   user's clients connect, or swap this user's after the bind;
/// - a mode with any bit beyond `0700` is set to `0700` (`fchmod(2)` on that
///   descriptor, so no link swapped in meanwhile is followed). A failed
///   `chmod` is an error, never ignored: the directory is then inspected
///   again and refused unless it is still this user's directory with no group
///   or other permission bits.
///
/// Only the directory itself is checked. Its ancestors are this user's
/// choice: a home directory reached through a symbolic link, as `/home` is on
/// some systems, stays usable. The shared temporary fallback that
/// [`portable_socket_path`] picks for a path too long for `sun_path` is
/// validated component by component instead.
///
/// Unlike [`ensure_private_socket_dir`], which refuses a task-manager
/// directory whose mode is not exactly `0700`, an existing directory of this
/// user is tightened: the parents this serves were created by older releases
/// with a `chmod` whose failure they ignored.
///
/// # Errors
/// The directory cannot be created, opened or tightened, or is refused
/// (`PermissionDenied`, naming the path and the reason).
#[cfg(unix)]
pub fn ensure_owner_only_socket_dir(dir: &std::path::Path) -> std::io::Result<()> {
    // SAFETY: geteuid(2) has no preconditions and cannot fail.
    ensure_owner_only_socket_dir_as(dir, unsafe { libc::geteuid() })
}

/// [`ensure_owner_only_socket_dir`] for a process whose effective uid is
/// `own_uid`.
#[cfg(unix)]
fn ensure_owner_only_socket_dir_as(dir: &std::path::Path, own_uid: u32) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _};

    let refusal = |why: String| {
        std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("refusing the socket directory {}: {why}", dir.display()),
        )
    };
    if let Some(parent) = dir.parent().filter(|parent| !parent.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    match std::fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    let directory = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(dir)
        .map_err(|error| match error.raw_os_error() {
            Some(libc::ELOOP) | Some(libc::ENOTDIR) => {
                refusal("it is not a directory (a symbolic link or another file)".to_string())
            }
            _ => refusal(format!("it cannot be opened: {error}")),
        })?;
    let owned = |metadata: &std::fs::Metadata| {
        if metadata.uid() == own_uid {
            Ok(())
        } else {
            Err(refusal(format!(
                "it is owned by uid {}, not this user (uid {own_uid})",
                metadata.uid()
            )))
        }
    };
    let metadata = directory.metadata()?;
    owned(&metadata)?;
    if metadata.permissions().mode() & 0o7777 != 0o700 {
        directory
            .set_permissions(std::fs::Permissions::from_mode(0o700))
            .map_err(|error| {
                refusal(format!("it cannot be made owner-only (chmod 700): {error}"))
            })?;
    }
    let verified = directory.metadata()?;
    owned(&verified)?;
    let mode = verified.permissions().mode() & 0o7777;
    if mode & 0o077 != 0 {
        return Err(refusal(format!("its mode is {mode:o} after chmod 700")));
    }
    Ok(())
}

/// The file name of the task-manager socket in every socket directory.
pub const TASK_MANAGER_SOCKET_FILE: &str = "task-manager.sock";

/// The task-manager sockets of a daemon with its own `AH_HOME`
/// (`specs/Auto-Daemonization.md` AD-AREQ10 and § Sockets and ports).
///
/// The socket lives in `$AH_HOME/run/task-manager/`, an owner-only directory
/// that holds it and nothing else, so a sandbox can carry that directory
/// read-only without carrying `$AH_HOME`, which holds the agents' writable
/// managed homes (`specs/Sandboxing/Local-Sandboxing-on-Linux.md` §5.4.1), or
/// `$AH_HOME/run/`, which holds other runtime state. During the transition
/// the daemon also serves the path its older builds bound and older clients
/// compute, `$AH_HOME/task-manager.sock`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AhHomeTaskManagerSockets {
    /// `$AH_HOME/run/task-manager/task-manager.sock`: the path a client tries
    /// first and the one a sandboxed workload is handed.
    pub run: std::path::PathBuf,
    /// `$AH_HOME/task-manager.sock`: the transition path.
    pub legacy: std::path::PathBuf,
}

impl AhHomeTaskManagerSockets {
    /// The layout of `ah_home`.
    pub fn of(ah_home: &std::path::Path) -> Self {
        Self {
            run: ah_home.join(AH_HOME_TASK_MANAGER_SOCKET_DIR).join(TASK_MANAGER_SOCKET_FILE),
            legacy: ah_home.join(TASK_MANAGER_SOCKET_FILE),
        }
    }

    /// Whether `path` names either socket of this layout.
    pub fn names(&self, path: &std::path::Path) -> bool {
        same_socket_path(path, &self.run) || same_socket_path(path, &self.legacy)
    }

    /// The two paths, the one a client tries first leading.
    pub fn candidates(&self) -> Vec<std::path::PathBuf> {
        vec![self.run.clone(), self.legacy.clone()]
    }
}

/// The task-manager sockets of this process's `AH_HOME` daemon: `AH_HOME` set
/// and non-empty, with no `AH_SOCKET_DIR` naming a socket directory explicitly
/// (`AH_SOCKET_DIR` still names the directory, as before), and the `run/`
/// socket path short enough to bind ([`unix_socket_path_fits`]). `None` off
/// Unix, where the socket is a named pipe. When the `run/` path does not fit
/// (a deep `AH_HOME`), there is no layout: the daemon and its clients use the
/// transition path `$AH_HOME/task-manager.sock` alone, both by this same rule
/// ([`task_manager_socket_path`]).
///
/// A daemon started with its own `AH_HOME` keeps its PID file and control
/// socket there (`ah_server::paths`, a plain `$AH_HOME/daemon.sock`), and its
/// task-manager socket below it the same way: joined, not validated or
/// created, so that a client merely asking for the path changes nothing on
/// disk. Its task-manager socket must be there (`specs/Auto-Daemonization.md`
/// § Sockets and ports): in the per-user socket directory it would be the
/// per-user daemon's path, which such a daemon once unlinked and took over, so
/// that every recorder started afterwards reported to it and none of their
/// sessions reached the fleet hub.
pub fn ah_home_task_manager_sockets() -> Option<AhHomeTaskManagerSockets> {
    #[cfg(windows)]
    {
        None
    }
    #[cfg(not(windows))]
    {
        ah_home_task_manager_sockets_from(|name| std::env::var_os(name))
    }
}

/// [`ah_home_task_manager_sockets`] with the environment passed in.
pub fn ah_home_task_manager_sockets_from(
    var: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> Option<AhHomeTaskManagerSockets> {
    ah_home_socket_base_from(var)
        .map(|ah_home| AhHomeTaskManagerSockets::of(&ah_home))
        .filter(|layout| unix_socket_path_fits(&layout.run))
}

/// The `AH_HOME` an `AH_HOME` daemon's task-manager socket follows: set and
/// non-empty, with no `AH_SOCKET_DIR`.
fn ah_home_socket_base_from(
    var: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> Option<std::path::PathBuf> {
    if var("AH_SOCKET_DIR").is_some() {
        return None;
    }
    var("AH_HOME")
        .filter(|ah_home| !ah_home.is_empty())
        .map(std::path::PathBuf::from)
}

/// The task-manager sockets a client of this process's daemon tries, in order:
/// for an `AH_HOME` daemon `run/` first and then the transition path (a daemon
/// that predates `run/` serves only that one); otherwise just
/// [`task_manager_socket_path`].
pub fn task_manager_socket_candidates() -> Vec<std::path::PathBuf> {
    match ah_home_task_manager_sockets() {
        Some(sockets) => sockets.candidates(),
        None => vec![task_manager_socket_path()],
    }
}

/// The task-manager sockets a client handed `socket` tries, in order: for
/// `$AH_HOME/run/task-manager/task-manager.sock` of this process's `AH_HOME` daemon, that
/// and then the transition path `$AH_HOME/task-manager.sock`, which a daemon
/// that predates `run/` serves alone (AD-AREQ10); otherwise `socket` alone.
pub fn task_manager_socket_fallbacks(socket: &std::path::Path) -> Vec<std::path::PathBuf> {
    task_manager_socket_fallbacks_in(socket, ah_home_task_manager_sockets().as_ref())
}

/// [`task_manager_socket_fallbacks`] with the `AH_HOME` layout passed in.
pub fn task_manager_socket_fallbacks_in(
    socket: &std::path::Path,
    layout: Option<&AhHomeTaskManagerSockets>,
) -> Vec<std::path::PathBuf> {
    match layout {
        Some(layout) if same_socket_path(socket, &layout.run) => {
            vec![socket.to_path_buf(), layout.legacy.clone()]
        }
        _ => vec![socket.to_path_buf()],
    }
}

/// The task-manager sockets a daemon configured with `configured` (its
/// `--task-manager-sock`, or [`task_manager_socket_path`]) binds, with the
/// path it serves first: both sockets of `layout`, `run/` first, when
/// `configured` is either of them, so that a daemon handed the transition path
/// (a hot-upgrade successor of a daemon that predates `run/`, or a cold start
/// by an older recorder) also binds `run/`; otherwise `configured` alone.
pub fn daemon_task_manager_socket_paths(
    configured: &std::path::Path,
    layout: Option<&AhHomeTaskManagerSockets>,
) -> Vec<std::path::PathBuf> {
    match layout {
        Some(layout) if layout.names(configured) => layout.candidates(),
        _ => vec![configured.to_path_buf()],
    }
}

/// How long a client waits for a task-manager socket that is not its last
/// candidate to answer before it tries the next one
/// ([`connect_task_manager_socket`]).
pub const TASK_MANAGER_CANDIDATE_PROBE_TIMEOUT: std::time::Duration =
    std::time::Duration::from_millis(1500);

/// Whether a daemon accepts connections on `path` now, within `budget`.
///
/// A connect alone does not tell: a listening socket nobody accepts on (one
/// an in-place exec passed to an image that did not take it) completes the
/// connect into its listen queue and then never answers. The probe sends a
/// [`TaskManagerMessage::PassthroughPing`] as the opening frame and waits for
/// any answer: a current daemon answers it with a pong, an older one closes
/// the connection on an opening frame it does not expect; either shows it
/// accepted. A socket in nobody's accept loop answers neither.
pub async fn task_manager_socket_answers(
    path: &std::path::Path,
    budget: std::time::Duration,
) -> bool {
    let probe = async {
        // A listener of another user is no daemon of ours: it gets no frame
        // and does not count as an answer (`connect_same_user`).
        let mut stream = crate::task_manager_ipc::connect_same_user(path).await.ok()?;
        stream
            .write_all(&TaskManagerMessage::PassthroughPing(0).to_length_prefixed_bytes())
            .await
            .ok()?;
        let mut byte = [0u8; 1];
        // Ok(0) is the EOF of an older daemon that refused the frame; an
        // error is a connection reset by a socket that closed unaccepted.
        // Either count is an answer: 0 (EOF) or the first byte of a pong.
        let _answered: usize = stream.read(&mut byte).await.ok()?;
        Some(())
    };
    matches!(tokio::time::timeout(budget, probe).await, Ok(Some(())))
}

/// Connect to the first of `candidates` that a daemon serves
/// ([`task_manager_socket_candidates`], or a PID file's
/// `task_manager_socks`): each candidate but the last must answer
/// [`task_manager_socket_answers`] within `probe_budget`; the last is
/// connected to as it is, so the error is the last candidate's. Returns the
/// path connected to with the stream.
///
/// Every connection is to a listener of this user
/// ([`ah_ipc::connect_same_user`]): the caller writes on the stream, and a
/// socket another account put at a candidate path receives nothing.
///
/// # Errors
/// No candidate, or the last candidate's connect error (`PermissionDenied`
/// for a listener of another user).
pub async fn connect_task_manager_socket(
    candidates: &[std::path::PathBuf],
    probe_budget: std::time::Duration,
) -> std::io::Result<(std::path::PathBuf, crate::task_manager_ipc::BoxedIpcStream)> {
    let Some((last, earlier)) = candidates.split_last() else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "no task-manager socket to connect to",
        ));
    };
    for candidate in earlier {
        if task_manager_socket_answers(candidate, probe_budget).await {
            if let Ok(stream) = crate::task_manager_ipc::connect_same_user(candidate).await {
                return Ok((candidate.clone(), stream));
            }
        }
    }
    let stream = crate::task_manager_ipc::connect_same_user(last).await?;
    Ok((last.clone(), stream))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "linux")]
    use ah_process_output::ReliableOutput;
    use std::io::Write;

    /// The ACP wrapper's daemon is both coordinates or none: a lone or empty
    /// one leaves the wrapper on its own discovery rather than pairing the
    /// launch's PID file with a default control socket.
    #[test]
    fn acp_client_daemon_needs_both_coordinates() {
        let vars = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| std::ffi::OsString::from(value))
            }
        };
        assert_eq!(
            AcpClientDaemon::from_vars(vars(&[
                (ACP_CLIENT_DAEMON_PID_FILE_ENV, "/t/ah-home/server.pid"),
                (
                    ACP_CLIENT_DAEMON_CONTROL_SOCK_ENV,
                    "/t/ah-home/control.sock"
                ),
            ])),
            Some(AcpClientDaemon {
                pid_file: "/t/ah-home/server.pid".into(),
                control_sock: "/t/ah-home/control.sock".into(),
            })
        );
        assert_eq!(
            AcpClientDaemon::from_vars(vars(&[(
                ACP_CLIENT_DAEMON_PID_FILE_ENV,
                "/t/ah-home/server.pid"
            )])),
            None
        );
        assert_eq!(
            AcpClientDaemon::from_vars(vars(&[
                (ACP_CLIENT_DAEMON_PID_FILE_ENV, "/t/ah-home/server.pid"),
                (ACP_CLIENT_DAEMON_CONTROL_SOCK_ENV, ""),
            ])),
            None
        );
        let daemon = AcpClientDaemon {
            pid_file: "/p".into(),
            control_sock: "/c".into(),
        };
        let pairs: Vec<&str> = daemon.env_pairs().iter().map(|(key, _)| *key).collect();
        assert_eq!(pairs, AcpClientDaemon::ENV_KEYS);
    }

    /// A session id is one file name in the runners directory whatever it
    /// holds, and the agent file sits beside its manifest.
    #[test]
    fn runner_manifest_names_are_one_file_per_session() {
        assert_eq!(runner_manifest_file_name("01JZABC"), "01JZABC.json");
        assert_eq!(
            runner_manifest_file_name("demo-repo/feature"),
            "demo-repo%2Ffeature.json"
        );
        assert_eq!(runner_manifest_file_name("../x"), "%2E%2E%2Fx.json");
        assert_eq!(runner_manifest_file_name("x.agent"), "x%2Eagent.json");
        assert_eq!(
            runner_agent_file_for_manifest(std::path::Path::new("/run/ah/runners/s1.json")),
            std::path::Path::new("/run/ah/runners/s1.agent.json")
        );
    }
    #[cfg(unix)]
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    #[cfg(unix)]
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::sync::{LazyLock, Mutex};

    static ENV_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

    /// The overflow uid stands for an unmapped owner only in a user namespace
    /// that does not map it.
    ///
    /// Pure string parsing, so deliberately not `cfg(unix)`: it runs on every
    /// OS, and it is what keeps `owner_is_unmapped` (gated
    /// `any(target_os = "linux", test)`) from being dead code in non-Linux
    /// test builds.
    #[test]
    #[serial_test::parallel(env)]
    fn only_an_unmapped_overflow_owner_counts_as_root() {
        // An Agent Harbor sandbox: only the caller's uid is mapped.
        assert!(owner_is_unmapped(
            65534,
            "      1003       1003          1\n",
            65534
        ));
        // The initial namespace maps every uid: `nobody` owns its directories.
        assert!(!owner_is_unmapped(
            65534,
            "         0          0 4294967295\n",
            65534
        ));
        // A subordinate map that covers the overflow uid.
        assert!(!owner_is_unmapped(65534, "0 100000 65536\n", 65534));
        // Any other owner is what `stat` says it is.
        assert!(!owner_is_unmapped(1004, "1003 1003 1\n", 65534));
        // A map that cannot be read proves nothing.
        assert!(!owner_is_unmapped(65534, "", 65534));
        assert!(!owner_is_unmapped(65534, "1003 1003\n", 65534));
    }

    /// Inside a user namespace that maps only this user — the shape of every
    /// Agent Harbor sandbox — `/` reads as owned by the overflow uid, and a
    /// socket base below it must still validate (it failed closed to
    /// `/dev/null` before: the daemon could not bind its task-manager socket
    /// and a sandboxed recorder could not allocate its endpoint).
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::parallel(env)]
    fn a_socket_base_validates_in_a_user_namespace_that_maps_only_this_user() {
        use std::os::unix::process::CommandExt as _;
        const CHILD: &str = "AH_TEST_SCOPED_SOCKET_BASE_IN_USER_NAMESPACE";
        if let Some(base) = std::env::var_os(CHILD) {
            // The re-executed copy, inside the namespace.
            let root_owner = std::fs::metadata("/").expect("stat /").uid();
            let own = unsafe { libc::geteuid() };
            let _ = writeln!(std::io::stdout(), "ROOT-OWNER {root_owner} EUID {own}");
            assert!(
                root_owner != 0 && root_owner != own,
                "`/` must read as owned by an unmapped uid here"
            );
            let result = validate_scoped_socket_base_unix(std::path::Path::new(&base));
            let _ = writeln!(std::io::stdout(), "VALIDATION {result:?}");
            std::process::exit(if result.is_ok() { 0 } else { 3 });
        }

        let dir = tempfile::tempdir().expect("tempdir");
        let base = dir.path().join("sockets");
        let uid = unsafe { libc::geteuid() };
        let uid_map = format!("{uid} {uid} 1");
        let uid_map_path = c"/proc/self/uid_map";
        let mut command = std::process::Command::new(std::env::current_exe().expect("test binary"));
        command
            .args([
                "--exact",
                "task_manager_wire::tests::a_socket_base_validates_in_a_user_namespace_that_maps_only_this_user",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(CHILD, &base);
        // SAFETY: only system calls on data prepared before the fork.
        unsafe {
            command.pre_exec(move || {
                if libc::unshare(libc::CLONE_NEWUSER) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                let fd = libc::open(uid_map_path.as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC);
                if fd < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                let written = libc::write(fd, uid_map.as_ptr().cast(), uid_map.len());
                libc::close(fd);
                if written != uid_map.len() as isize {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let output = command.reliable_output().expect("re-execute the test in a user namespace");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success(),
            "the socket base must validate inside the namespace ({:?}):\n{stdout}\n{}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(stdout.contains("VALIDATION Ok"), "{stdout}");
    }

    struct WireFailureLog {
        file: std::fs::File,
        path: std::path::PathBuf,
    }

    impl WireFailureLog {
        fn new(test_name: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "ah-core-task-manager-wire-{test_name}-{}-{}.log",
                std::process::id(),
                uuid::Uuid::new_v4()
            ));
            let file = std::fs::File::create(&path).expect("create task-manager wire test log");
            Self { file, path }
        }

        fn record(&mut self, value: impl std::fmt::Display) {
            writeln!(self.file, "{value}").expect("write task-manager wire test log");
        }
    }

    impl Drop for WireFailureLog {
        fn drop(&mut self) {
            let _ = self.file.flush();
            if std::thread::panicking() {
                let size = std::fs::metadata(&self.path).map(|meta| meta.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "test log: {} ({size} bytes)",
                    self.path.display()
                );
            }
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn stable_prompt_operation_and_ack_round_trip() {
        let mut log = WireFailureLog::new("stable-prompt-round-trip");
        let frames = [
            TaskManagerMessage::PromptSubscriberReady(1),
            TaskManagerMessage::TerminalStatusPublished(1),
            TaskManagerMessage::ProducerDrained(PRODUCER_DRAINED_VERSION_CURRENT),
            TaskManagerMessage::SendPromptOperation(PromptOperationPayload {
                operation_id: b"operation-123".to_vec(),
                prompt: b"continue".to_vec(),
            }),
            TaskManagerMessage::PromptDeliveryAck(PromptDeliveryAckPayload {
                operation_id: b"operation-123".to_vec(),
                accepted: 1,
                detail: Vec::new(),
            }),
        ];
        for frame in frames {
            let (mut writer, mut reader) = tokio::io::duplex(1024);
            frame.write_to(&mut writer).await.expect("write prompt protocol frame");
            let decoded = TaskManagerMessage::read_from(&mut reader)
                .await
                .expect("read prompt protocol frame");
            log.record(format!("frame={frame:?} decoded={decoded:?}"));
            assert_eq!(decoded, frame);
        }
    }

    /// `RegisterRecorderControl` is APPENDED to the SSZ union: every existing
    /// selector keeps its byte, so an older peer still decodes every frame it
    /// knew, and the new opener round-trips with and without a session socket.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn recorder_control_registration_is_appended_and_round_trips() {
        use ssz::Encode;
        let mut log = WireFailureLog::new("recorder-control-registration");
        let capability = crate::recorder_control::RecorderControlCapability::mint();
        let drained = TaskManagerMessage::ProducerDrained(PRODUCER_DRAINED_VERSION_CURRENT);
        let with_socket =
            TaskManagerMessage::RegisterRecorderControl(RegisterRecorderControlPayload::new(
                "ses-1",
                Some(std::path::Path::new("/run/ah-sess/ses-1/recorder.sock")),
                &capability,
            ));
        let without_socket = TaskManagerMessage::RegisterRecorderControl(
            RegisterRecorderControlPayload::new("ses-1", None, &capability),
        );
        let verdict = TaskManagerMessage::RecorderControlVerdict(RECORDER_CONTROL_ACCEPTED);
        log.record(format!(
            "drained selector={} control selector={} verdict selector={}",
            drained.as_ssz_bytes()[0],
            with_socket.as_ssz_bytes()[0],
            verdict.as_ssz_bytes()[0]
        ));
        assert_eq!(
            drained.as_ssz_bytes()[0],
            22,
            "existing selectors must not move"
        );
        assert_eq!(
            with_socket.as_ssz_bytes()[0],
            23,
            "the new variant must be appended"
        );
        assert_eq!(
            verdict.as_ssz_bytes()[0],
            24,
            "the verdict must be appended after the opener"
        );

        for frame in [with_socket, without_socket, verdict] {
            let (mut writer, mut reader) = tokio::io::duplex(1024);
            frame.write_to(&mut writer).await.expect("write recorder control frame");
            let decoded = TaskManagerMessage::read_from(&mut reader)
                .await
                .expect("read recorder control frame");
            log.record(format!("frame={frame:?} decoded={decoded:?}"));
            assert_eq!(decoded, frame);
        }
        let payload = RegisterRecorderControlPayload::new("ses-1", None, &capability);
        assert_eq!(payload.session_socket_path(), None);
        assert_eq!(payload.capability, capability.as_bytes());
        // Frames are logged with `{:?}`; the capability must never be.
        let printed = format!(
            "{:?}",
            TaskManagerMessage::RegisterRecorderControl(payload.clone())
        );
        assert!(
            !printed.contains(&format!("{:?}", capability.as_bytes()))
                && !printed.contains(&hex::encode(capability.as_bytes())),
            "the capability leaked into Debug output: {printed}"
        );
        assert!(printed.contains("ses-1"), "{printed}");
    }

    /// The turn-interrupt frames (`specs/REST-Service/API.md` § Interrupt the
    /// Current Turn) are APPENDED after `NativeFilesChanged`, so every earlier
    /// selector keeps its byte, and each round-trips.
    ///
    /// @tag ah-core task-manager-wire
    /// @spec specs/REST-Service/API.md#interrupt-the-current-turn
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn turn_interrupt_frames_are_appended_and_round_trip() {
        use ssz::Encode;
        let mut log = WireFailureLog::new("turn-interrupt-frames");
        let last_before = TaskManagerMessage::EventsAcknowledged(EventsAcknowledgedPayload {
            last_written_seq: 1,
        });
        let interrupt = TaskManagerMessage::InterruptTurn(INTERRUPT_TURN_CURRENT);
        let register = TaskManagerMessage::RegisterTurnControl(b"session-1".to_vec());
        let base = last_before.as_ssz_bytes()[0];
        log.record(format!(
            "events_acknowledged={base} interrupt={} register={}",
            interrupt.as_ssz_bytes()[0],
            register.as_ssz_bytes()[0]
        ));
        assert_eq!(
            interrupt.as_ssz_bytes()[0],
            base + 1,
            "appended after every frame that exists"
        );
        assert_eq!(register.as_ssz_bytes()[0], base + 2);
        for frame in [interrupt, register] {
            let (mut writer, mut reader) = tokio::io::duplex(1024);
            frame.write_to(&mut writer).await.expect("write frame");
            let decoded = TaskManagerMessage::read_from(&mut reader).await.expect("read frame");
            log.record(format!("frame={frame:?} decoded={decoded:?}"));
            assert_eq!(decoded, frame);
        }
    }

    /// The upgrade frames of Live-Upgrades "Stop and resume" (steps 1 and 2) are
    /// APPENDED to the SSZ union after `ScreenBacklogRequest`, in the order the
    /// spec introduces them, so every earlier selector keeps its byte; each
    /// round-trips with its fields, and a payload that is not UTF-8 reads back
    /// lossily rather than failing the decode.
    /// `specs/Auto-Daemonization.md` § "Delivery acknowledgements": the
    /// acknowledgement is appended after every message that exists, and
    /// round-trips; the producer's request is a frame numbered 0 whose body
    /// no reader decodes as an event, so a daemon that predates it drops it
    /// whether or not it knows carriers.
    #[tokio::test]
    async fn delivery_acknowledgements_are_appended_and_their_request_is_never_an_event() {
        use ssz::Encode;
        let mut log = WireFailureLog::new("delivery-acknowledgements");
        let native = TaskManagerMessage::NativeFilesChanged(NativeFilesChangedPayload {
            version: NATIVE_WATCH_VERSION_CURRENT,
            rescan: 0,
            paths: Vec::new(),
            kinds: Vec::new(),
        });
        let ack = TaskManagerMessage::EventsAcknowledged(EventsAcknowledgedPayload {
            last_written_seq: 91_655_739,
        });
        log.record(format!(
            "native={} ack={}",
            native.as_ssz_bytes()[0],
            ack.as_ssz_bytes()[0]
        ));
        assert_eq!(
            ack.as_ssz_bytes()[0],
            native.as_ssz_bytes()[0] + 1,
            "the acknowledgement is appended after every message that exists"
        );
        let (mut writer, mut reader) = tokio::io::duplex(1024);
        ack.write_to(&mut writer).await.expect("write acknowledgement");
        assert_eq!(
            TaskManagerMessage::read_from(&mut reader).await.expect("read acknowledgement"),
            ack
        );

        let request = SessionEventSeqPayload::delivery_acknowledgements_request();
        assert_eq!(request.seq, DELIVERY_ACKNOWLEDGEMENTS_REQUEST_SEQ);
        assert_eq!(
            request.seq, USAGE_TIMING_CARRIER_SEQ,
            "numbered like every carrier"
        );
        assert!(request.is_delivery_acknowledgements_request());
        assert!(
            request.decode_events().is_err(),
            "a carrier-aware daemon that predates the request must fail to decode it"
        );
        let event = SessionEvent::status(ah_rest_api_contract::SessionStatus::Running, 1);
        assert!(!SessionEventSeqPayload::new(0, &event).is_delivery_acknowledgements_request());
        assert!(
            !SessionEventSeqPayload {
                seq: 1,
                event_bytes: DELIVERY_ACKNOWLEDGEMENTS_REQUEST_MARKER.to_vec()
            }
            .is_delivery_acknowledgements_request(),
            "only a frame numbered 0 is the request"
        );
        let frame = TaskManagerMessage::SessionEventSeq(request.clone());
        let (mut writer, mut reader) = tokio::io::duplex(1024);
        frame.write_to(&mut writer).await.expect("write request");
        assert_eq!(
            TaskManagerMessage::read_from(&mut reader).await.expect("read request"),
            frame
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn upgrade_frames_are_appended_and_round_trip() {
        use ssz::Encode;
        let mut log = WireFailureLog::new("upgrade-frames");
        let screen = TaskManagerMessage::ScreenBacklogRequest(SCREEN_BACKLOG_REQUEST_CURRENT);
        let prepare = TaskManagerMessage::PrepareUpgrade(PrepareUpgradePayload::new(
            "/nix/store/new-claude/bin/claude",
            "/nix/store/new-ah",
        ));
        let replacing = TaskManagerMessage::RunnerReplacing(RunnerReplacingPayload::upgrade(
            7, "2.1.312", "2.1.320",
        ));
        let prepared = TaskManagerMessage::UpgradePrepared(UpgradePreparedPayload::fenced());
        let aborted = TaskManagerMessage::UpgradePrepared(UpgradePreparedPayload::aborted("input"));
        let replacing_aborted = TaskManagerMessage::RunnerReplacingAborted(
            RunnerReplacingAbortedPayload::new(7, "handoff-write-failed"),
        );
        log.record(format!(
            "screen={} prepare={} replacing={} prepared={} replacing_aborted={}",
            screen.as_ssz_bytes()[0],
            prepare.as_ssz_bytes()[0],
            replacing.as_ssz_bytes()[0],
            prepared.as_ssz_bytes()[0],
            replacing_aborted.as_ssz_bytes()[0]
        ));
        let base = screen.as_ssz_bytes()[0];
        assert_eq!(base, 25, "existing selectors must not move");
        assert_eq!(prepare.as_ssz_bytes()[0], base + 1);
        assert_eq!(replacing.as_ssz_bytes()[0], base + 2);
        assert_eq!(prepared.as_ssz_bytes()[0], base + 3);
        assert_eq!(
            replacing_aborted.as_ssz_bytes()[0],
            base + 4,
            "the abort frame is appended after every frame that exists"
        );

        for frame in [
            prepare.clone(),
            replacing.clone(),
            prepared,
            aborted.clone(),
            replacing_aborted.clone(),
        ] {
            let (mut writer, mut reader) = tokio::io::duplex(1024);
            frame.write_to(&mut writer).await.expect("write upgrade frame");
            let decoded =
                TaskManagerMessage::read_from(&mut reader).await.expect("read upgrade frame");
            log.record(format!("frame={frame:?} decoded={decoded:?}"));
            assert_eq!(decoded, frame);
        }

        let TaskManagerMessage::PrepareUpgrade(request) = prepare else {
            unreachable!()
        };
        assert_eq!(
            request.target_agent_text(),
            "/nix/store/new-claude/bin/claude"
        );
        assert_eq!(request.target_runner_text(), "/nix/store/new-ah");
        let TaskManagerMessage::RunnerReplacing(fence) = replacing else {
            unreachable!()
        };
        assert_eq!(fence.generation, 7);
        assert_eq!(fence.reason_text(), RUNNER_REPLACING_UPGRADE);
        assert_eq!(
            (fence.from_text(), fence.to_text()),
            ("2.1.312".into(), "2.1.320".into())
        );
        let TaskManagerMessage::RunnerReplacingAborted(lifted) = replacing_aborted else {
            unreachable!()
        };
        assert_eq!(lifted.generation, 7);
        assert_eq!(lifted.reason_text(), "handoff-write-failed");
        let TaskManagerMessage::UpgradePrepared(reply) = aborted else {
            unreachable!()
        };
        assert_eq!(reply.outcome(), UpgradePrepareOutcome::Aborted);
        assert_eq!(reply.detail_text(), "input");
        assert_eq!(
            UpgradePreparedPayload {
                outcome: 200,
                detail: vec![0xff]
            }
            .outcome(),
            UpgradePrepareOutcome::Aborted,
            "an outcome this build does not know is never read as a fence"
        );
    }

    /// The publication barrier must be announced *in band* and strictly after
    /// the producer's last event, and the legacy EOF barrier must still follow
    /// it. A producer that only half-closed would be invisible to the task
    /// manager on Windows, where a named pipe's `poll_shutdown` is a flush.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn finishing_a_producer_stream_announces_the_drain_before_eof() {
        let mut log = WireFailureLog::new("finish-producer-stream");
        let (mut producer, mut consumer) = tokio::io::duplex(1024);

        TaskManagerMessage::SessionEvent(SessionEvent::status(
            ah_rest_api_contract::SessionStatus::Completed,
            chrono::Utc::now().timestamp_millis() as u64,
        ))
        .write_to(&mut producer)
        .await
        .expect("write the producer's final event");
        finish_producer_stream(&mut producer).await.expect("finish the producer stream");

        let event = TaskManagerMessage::read_from(&mut consumer)
            .await
            .expect("read the producer's final event");
        let barrier = TaskManagerMessage::read_from(&mut consumer)
            .await
            .expect("read the producer's drain announcement");
        let after_barrier = TaskManagerMessage::read_from(&mut consumer).await;
        log.record(format!(
            "event={event:?} barrier={barrier:?} after_barrier={after_barrier:?}"
        ));

        assert!(matches!(event, TaskManagerMessage::SessionEvent(_)));
        assert_eq!(
            barrier,
            TaskManagerMessage::ProducerDrained(PRODUCER_DRAINED_VERSION_CURRENT)
        );
        assert_eq!(
            after_barrier.expect_err("the legacy EOF barrier must follow the frame").kind(),
            std::io::ErrorKind::UnexpectedEof
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn declared_oversized_frame_is_rejected_before_payload_read() {
        let mut log = WireFailureLog::new("oversized-frame");
        let (mut writer, mut reader) = tokio::io::duplex(16);
        writer
            .write_all(&((MAX_TASK_MANAGER_FRAME_BYTES as u32) + 1).to_le_bytes())
            .await
            .expect("write oversized length declaration");
        let result = TaskManagerMessage::read_from(&mut reader).await;
        log.record(format!("result={result:?}"));
        let error = result.expect_err("oversized declaration must fail before payload read");
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
        assert!(error.to_string().contains("exceeds maximum"));
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn oversized_outbound_prompt_is_rejected_before_socket_write() {
        let mut log = WireFailureLog::new("oversized-outbound-prompt");
        let frame = TaskManagerMessage::SendPromptOperation(PromptOperationPayload {
            operation_id: b"oversized-operation".to_vec(),
            prompt: vec![b'x'; MAX_TASK_MANAGER_FRAME_BYTES],
        });
        let (mut writer, mut reader) = tokio::io::duplex(16);
        let result = frame.write_to(&mut writer).await;
        let unread = tokio::time::timeout(std::time::Duration::from_millis(10), async {
            let mut byte = [0u8; 1];
            reader.read_exact(&mut byte).await
        })
        .await;
        log.record(format!("result={result:?} unread={unread:?}"));

        let error = result.expect_err("oversized outbound frame must be rejected");
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
        assert!(error.to_string().contains("exceeds maximum"));
        assert!(unread.is_err(), "rejected frame wrote bytes to the socket");
    }

    #[cfg(unix)]
    struct SocketTestLog {
        file: std::fs::File,
        path: std::path::PathBuf,
    }

    #[cfg(unix)]
    impl SocketTestLog {
        fn new(test_name: &str) -> Self {
            let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("target/test-logs/task-manager-wire");
            std::fs::create_dir_all(&dir).expect("create socket test log directory");
            let named = tempfile::Builder::new()
                .prefix(&format!("{test_name}-"))
                .suffix(".log")
                .tempfile_in(&dir)
                .expect("create unique socket test log");
            let (file, path) = named.keep().expect("persist socket test log");
            Self { file, path }
        }

        fn write_line(&mut self, line: impl AsRef<str>) {
            writeln!(self.file, "{}", line.as_ref()).expect("write socket test log");
        }

        fn failure_hint(&self) -> String {
            let size = self.file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
            format!("full test log: {} ({size} bytes)", self.path.display())
        }
    }

    #[cfg(unix)]
    struct SocketDirEnvGuard(Option<std::ffi::OsString>);

    #[cfg(unix)]
    impl SocketDirEnvGuard {
        fn set(path: &std::path::Path) -> Self {
            let old_value = std::env::var_os("AH_SOCKET_DIR");
            std::env::set_var("AH_SOCKET_DIR", path);
            Self(old_value)
        }
    }

    #[cfg(unix)]
    impl Drop for SocketDirEnvGuard {
        fn drop(&mut self) {
            if let Some(value) = self.0.as_ref() {
                std::env::set_var("AH_SOCKET_DIR", value);
            } else {
                std::env::remove_var("AH_SOCKET_DIR");
            }
        }
    }

    /// Spell `path` in the same namespace production budgets, hashes and
    /// validates a configured socket base in.
    ///
    /// `tempfile::Builder::tempdir_in("/tmp")` hands the fixture back a path
    /// spelled through the caller-supplied `/tmp` prefix. On Darwin `/tmp`,
    /// `/var` and `/etc` are symlinks into `/private`
    /// (see hier(7): <https://keith.github.io/xcode-man-pages/hier.7.html>),
    /// and [`absolute_scoped_socket_base`] deliberately rewrites a configured
    /// base into that canonical `/private/...` namespace so the portable
    /// pathname budget, the top-down component validation and the
    /// deterministic [`short_socket_dir_for_base`] hash all operate on the
    /// path the kernel actually resolves.
    ///
    /// A fixture that kept the `/tmp` spelling would therefore plant its
    /// hostile entries under a hash production never computes, and would
    /// measure its byte budgets against a prefix eight bytes shorter than the
    /// one production measures. Both make the fixture miss rather than make
    /// production unsafe, so every path-sensitive fixture below resolves its
    /// root through this helper first. On Linux this is the identity.
    ///
    /// `path` must already exist, because this resolves real symlinks instead
    /// of trusting production's lexical rewrite: the `assert_eq!` below is an
    /// independent check that production's normalization agrees with the
    /// filesystem, i.e. that the canonical spelling is a fixed point of base
    /// resolution. Build non-existent fixture paths by joining onto the
    /// resolved root.
    #[cfg(unix)]
    fn canonical_socket_fixture_root(path: &std::path::Path) -> std::path::PathBuf {
        let canonical = std::fs::canonicalize(path).unwrap_or_else(|error| {
            panic!(
                "canonicalize socket fixture root {}: {error}",
                path.display()
            )
        });
        let resolved = absolute_scoped_socket_base(&canonical)
            .expect("canonical socket fixture root must be a valid configured base");
        assert_eq!(
            resolved, canonical,
            "production base resolution must treat the canonical fixture root as a fixed point"
        );
        canonical
    }

    #[cfg(unix)]
    struct PermissionRestoreGuard {
        path: std::path::PathBuf,
        permissions: std::fs::Permissions,
    }

    #[cfg(unix)]
    impl PermissionRestoreGuard {
        fn set_mode(path: &std::path::Path, mode: u32) -> Self {
            let permissions = std::fs::symlink_metadata(path)
                .expect("read permissions before test mode change")
                .permissions();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
                .expect("set test directory mode");
            Self {
                path: path.to_path_buf(),
                permissions,
            }
        }
    }

    #[cfg(unix)]
    impl Drop for PermissionRestoreGuard {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(&self.path, self.permissions.clone());
        }
    }

    /// Verifies all TaskManagerMessage variants serialize and deserialize correctly.
    #[tokio::test]
    #[serial_test::parallel(env)]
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

        let prompt_subscriber = TaskManagerMessage::RegisterPromptSubscriber(b"sess-7".to_vec());
        let (mut a, mut b) = duplex(1024);
        prompt_subscriber
            .write_to(&mut a)
            .await
            .expect("write prompt subscriber registration");
        let decoded = TaskManagerMessage::read_from(&mut b)
            .await
            .expect("read prompt subscriber registration");
        assert_eq!(decoded, prompt_subscriber);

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
    #[serial_test::serial(env)]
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
    #[serial_test::serial(env)]
    fn portable_socket_path_preserves_short_socket_dir() {
        let _guard = ENV_LOCK.lock().expect("env lock");
        let prior = std::env::var_os("AH_SOCKET_DIR");
        let socket_base =
            canonical_socket_fixture_root(std::path::Path::new("/tmp")).join(format!(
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
    #[serial_test::serial(env)]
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

    /// Verifies the deterministic stable-path fallback never follows a
    /// pre-created symlink and instead returns an endpoint that cannot bind.
    ///
    /// @tag ipc
    /// @tag regression
    /// @tag security
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn portable_socket_path_rejects_precreated_fallback_symlink() {
        struct SymlinkCleanup(std::path::PathBuf);

        impl Drop for SymlinkCleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(&self.0);
            }
        }

        let _guard = ENV_LOCK.lock().expect("env lock");
        let mut log =
            SocketTestLog::new("portable_socket_path_rejects_precreated_fallback_symlink");
        let root = tempfile::Builder::new()
            .prefix("ah-core-portable-symlink-")
            .tempdir_in("/tmp")
            .expect("create portable symlink test root");
        // Plant the hostile entry at the fallback production will really
        // select: the fallback name hashes the resolved base, not the `/tmp`
        // spelling handed back by `tempdir_in`.
        let root_path = canonical_socket_fixture_root(root.path());
        let socket_base = root_path.join("long-socket-base-".repeat(8));
        let fallback_dir = short_socket_dir_for_base(&socket_base);
        let hostile_target = root_path.join("hostile-target");
        std::fs::create_dir(&hostile_target).expect("create hostile fallback target");
        let target_mode_before = std::fs::symlink_metadata(&hostile_target)
            .expect("hostile target metadata")
            .permissions()
            .mode()
            & 0o7777;
        assert!(
            std::fs::symlink_metadata(&fallback_dir).is_err(),
            "unique fallback fixture must not already exist; {}",
            log.failure_hint()
        );
        std::os::unix::fs::symlink(&hostile_target, &fallback_dir)
            .expect("pre-create fallback symlink");
        let _fallback_cleanup = SymlinkCleanup(fallback_dir.clone());
        log.write_line(format!("socket_base={}", socket_base.display()));
        log.write_line(format!("fallback_dir={}", fallback_dir.display()));
        log.write_line(format!("hostile_target={}", hostile_target.display()));

        let _socket_dir = SocketDirEnvGuard::set(&socket_base);
        let path = portable_socket_path("task-manager.sock");
        log.write_line(format!("portable_path={}", path.display()));

        assert_eq!(
            path,
            std::path::PathBuf::from("/dev/null/task-manager.sock"),
            "an untrusted fallback must select the fail-closed endpoint; {}",
            log.failure_hint()
        );
        assert!(
            std::os::unix::net::UnixListener::bind(&path).is_err(),
            "the fail-closed endpoint must not be bindable; {}",
            log.failure_hint()
        );
        let target_mode_after = std::fs::symlink_metadata(&hostile_target)
            .expect("hostile target metadata after rejection")
            .permissions()
            .mode()
            & 0o7777;
        assert_eq!(
            target_mode_after,
            target_mode_before,
            "fallback validation must not follow or chmod the symlink target; {}",
            log.failure_hint()
        );
        assert!(
            !socket_base.exists(),
            "fallback selection must not create the rejected overlong base; {}",
            log.failure_hint()
        );
    }

    /// Verifies a deterministic fallback that is writable only because of
    /// sticky shared-directory semantics is still hardened to owner-only mode.
    ///
    /// @tag ipc
    /// @tag regression
    /// @tag security
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn portable_socket_path_hardens_sticky_writable_fallback() {
        struct DirectoryCleanup(std::path::PathBuf);

        impl Drop for DirectoryCleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let _guard = ENV_LOCK.lock().expect("env lock");
        let mut log = SocketTestLog::new("portable_socket_path_hardens_sticky_writable_fallback");
        let root = tempfile::Builder::new()
            .prefix("ah-core-portable-sticky-")
            .tempdir_in("/tmp")
            .expect("create portable sticky test root");
        // The sticky fixture must occupy the fallback production will really
        // select, so hash the resolved base rather than the `/tmp` spelling.
        let socket_base =
            canonical_socket_fixture_root(root.path()).join("long-socket-base-".repeat(8));
        let fallback_dir = short_socket_dir_for_base(&socket_base);
        assert!(
            std::fs::symlink_metadata(&fallback_dir).is_err(),
            "unique fallback fixture must not already exist; {}",
            log.failure_hint()
        );
        std::fs::create_dir(&fallback_dir).expect("create sticky fallback directory");
        let _fallback_cleanup = DirectoryCleanup(fallback_dir.clone());
        std::fs::set_permissions(&fallback_dir, std::fs::Permissions::from_mode(0o1777))
            .expect("make fallback sticky and writable");
        log.write_line(format!("socket_base={}", socket_base.display()));
        log.write_line(format!("fallback_dir={}", fallback_dir.display()));

        let _socket_dir = SocketDirEnvGuard::set(&socket_base);
        let path = portable_socket_path("task-manager.sock");
        let fallback_mode = std::fs::symlink_metadata(&fallback_dir)
            .expect("hardened fallback metadata")
            .permissions()
            .mode()
            & 0o7777;
        log.write_line(format!("portable_path={}", path.display()));
        log.write_line(format!("fallback_mode={fallback_mode:o}"));

        assert_eq!(
            path,
            fallback_dir.join("task-manager.sock"),
            "a validated fallback must retain its stable path; {}",
            log.failure_hint()
        );
        assert_eq!(
            fallback_mode,
            0o700,
            "the deterministic fallback must be owner-only after revalidation; {}",
            log.failure_hint()
        );
    }

    /// Verifies a shared sticky preferred directory remains a valid ancestor,
    /// but a predictable endpoint is placed in its owner-only fallback child.
    ///
    /// @tag ipc
    /// @tag regression
    /// @tag security
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn portable_socket_path_relocates_shared_sticky_preferred_base() {
        struct DirectoryCleanup(std::path::PathBuf);

        impl Drop for DirectoryCleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let _guard = ENV_LOCK.lock().expect("env lock");
        let mut log =
            SocketTestLog::new("portable_socket_path_relocates_shared_sticky_preferred_base");
        let socket_base = tempfile::Builder::new()
            .prefix("ah-core-portable-shared-sticky-")
            .tempdir_in("/tmp")
            .expect("create shared sticky preferred base");
        std::fs::set_permissions(socket_base.path(), std::fs::Permissions::from_mode(0o1777))
            .expect("make preferred base shared and sticky");
        // `socket_base` stays alive only to own cleanup; every path-sensitive
        // step uses the resolved spelling production hashes and validates.
        let socket_base_path = canonical_socket_fixture_root(socket_base.path());
        let fallback_dir = short_socket_dir_for_base(&socket_base_path);
        assert!(
            std::fs::symlink_metadata(&fallback_dir).is_err(),
            "unique fallback fixture must not already exist; {}",
            log.failure_hint()
        );
        let _fallback_cleanup = DirectoryCleanup(fallback_dir.clone());
        log.write_line(format!("socket_base={}", socket_base_path.display()));
        log.write_line(format!("fallback_dir={}", fallback_dir.display()));

        let _socket_dir = SocketDirEnvGuard::set(&socket_base_path);
        let path = portable_socket_path("tm.sock");
        let preferred_mode = std::fs::symlink_metadata(&socket_base_path)
            .expect("preferred base metadata")
            .permissions()
            .mode()
            & 0o7777;
        let fallback_mode = std::fs::symlink_metadata(&fallback_dir)
            .expect("fallback metadata")
            .permissions()
            .mode()
            & 0o7777;
        log.write_line(format!("portable_path={}", path.display()));
        log.write_line(format!("preferred_mode={preferred_mode:o}"));
        log.write_line(format!("fallback_mode={fallback_mode:o}"));

        assert_eq!(
            path,
            fallback_dir.join("tm.sock"),
            "a shared sticky preferred base must relocate the stable endpoint; {}",
            log.failure_hint()
        );
        assert_eq!(
            preferred_mode,
            0o1777,
            "shared sticky ancestor semantics must remain intact; {}",
            log.failure_hint()
        );
        assert_eq!(
            fallback_mode,
            0o700,
            "the relocated stable endpoint base must be owner-only; {}",
            log.failure_hint()
        );
    }

    /// Verifies a short configured portable base is validated before creation
    /// and a symlink is rejected without changing its target.
    ///
    /// @tag ipc
    /// @tag regression
    /// @tag security
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn portable_socket_path_rejects_symlink_preferred_base() {
        let _guard = ENV_LOCK.lock().expect("env lock");
        let mut log = SocketTestLog::new("portable_socket_path_rejects_symlink_preferred_base");
        let root = tempfile::Builder::new()
            .prefix("ah-core-portable-preferred-symlink-")
            .tempdir_in("/tmp")
            .expect("create preferred symlink test root");
        let real_base = root.path().join("real-base");
        let socket_base = root.path().join("socket-base-link");
        std::fs::create_dir(&real_base).expect("create preferred symlink target");
        let target_mode_before = std::fs::symlink_metadata(&real_base)
            .expect("preferred target metadata")
            .permissions()
            .mode()
            & 0o7777;
        std::os::unix::fs::symlink(&real_base, &socket_base)
            .expect("create preferred base symlink");
        log.write_line(format!("socket_base={}", socket_base.display()));
        log.write_line(format!("real_base={}", real_base.display()));

        let _socket_dir = SocketDirEnvGuard::set(&socket_base);
        let path = portable_socket_path("tm.sock");
        log.write_line(format!("portable_path={}", path.display()));

        assert_eq!(
            path,
            std::path::PathBuf::from("/dev/null/tm.sock"),
            "an untrusted preferred base must select the fail-closed endpoint; {}",
            log.failure_hint()
        );
        assert_eq!(
            std::fs::symlink_metadata(&real_base)
                .expect("preferred target metadata after rejection")
                .permissions()
                .mode()
                & 0o7777,
            target_mode_before,
            "preferred-base validation must not follow or chmod the symlink target; {}",
            log.failure_hint()
        );
    }

    /// Verifies portable stable paths reject unsafe file-name components
    /// before consulting or modifying their configured directory.
    ///
    /// @tag ipc
    /// @tag regression
    /// @tag security
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn portable_socket_path_rejects_invalid_components() {
        let mut log = SocketTestLog::new("portable_socket_path_rejects_invalid_components");

        for invalid_name in ["", ".", "..", "nested/tm.sock", "/tmp/tm.sock"] {
            let path = portable_socket_path(invalid_name);
            log.write_line(format!(
                "invalid_name={invalid_name:?} portable_path={path:?}"
            ));
            assert_eq!(
                path,
                std::path::PathBuf::from("/dev/null/agent-harbor-invalid-socket"),
                "invalid component must fail closed; {}",
                log.failure_hint()
            );
            assert!(
                std::os::unix::net::UnixListener::bind(&path).is_err(),
                "fail-closed invalid endpoint must not be bindable; {}",
                log.failure_hint()
            );
        }
    }

    /// Verifies a valid but exceptionally long file name cannot overflow the
    /// deterministic fallback path budget.
    ///
    /// @tag ipc
    /// @tag regression
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn portable_socket_path_rejects_overlong_fallback() {
        let _guard = ENV_LOCK.lock().expect("env lock");
        let mut log = SocketTestLog::new("portable_socket_path_rejects_overlong_fallback");
        let root = tempfile::Builder::new()
            .prefix("ah-core-portable-overlong-")
            .tempdir_in("/tmp")
            .expect("create overlong portable test root");
        let socket_file_name = "s".repeat(128);
        let fallback_dir = short_socket_dir_for_base(root.path());
        assert!(
            std::fs::symlink_metadata(&fallback_dir).is_err(),
            "unique fallback fixture must not already exist; {}",
            log.failure_hint()
        );
        log.write_line(format!("socket_base={}", root.path().display()));
        log.write_line(format!("fallback_dir={}", fallback_dir.display()));

        let _socket_dir = SocketDirEnvGuard::set(root.path());
        let path = portable_socket_path(&socket_file_name);
        log.write_line(format!("portable_path={}", path.display()));

        assert!(
            path.starts_with("/dev/null"),
            "an overlong fallback must use the fail-closed base; {}",
            log.failure_hint()
        );
        assert!(
            std::os::unix::net::UnixListener::bind(&path).is_err(),
            "the overlong fail-closed endpoint must not be bindable; {}",
            log.failure_hint()
        );
        assert!(
            std::fs::symlink_metadata(&fallback_dir).is_err(),
            "an overlong fallback must be rejected before directory creation; {}",
            log.failure_hint()
        );
    }

    /// Verifies portable stable paths budget a relative configured base as the
    /// absolute pathname the kernel will use for a Unix socket bind.
    ///
    /// @tag ipc
    /// @tag regression
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn portable_socket_path_budgets_relative_socket_dir_as_absolute() {
        let _guard = ENV_LOCK.lock().expect("env lock");
        let mut log =
            SocketTestLog::new("portable_socket_path_budgets_relative_socket_dir_as_absolute");
        let current_dir = std::env::current_dir().expect("current directory");
        let root = tempfile::Builder::new()
            .prefix("ah-core-portable-relative-")
            .tempdir_in(&current_dir)
            .expect("create portable relative test root");
        let relative_root = root
            .path()
            .strip_prefix(&current_dir)
            .expect("tempfile returns a child of the current directory");
        let socket_file_name = "tm.sock";
        let component_len = (PORTABLE_UNIX_SOCKET_PATH_LIMIT - 1)
            .checked_sub(unix_socket_path_len(relative_root) + socket_file_name.len() + 2)
            .expect("relative test root leaves room for a path component");
        let relative_socket_base = relative_root.join("p".repeat(component_len));
        std::fs::create_dir(current_dir.join(&relative_socket_base))
            .expect("create relative portable socket base");
        let relative_candidate = relative_socket_base.join(socket_file_name);
        let absolute_candidate = current_dir.join(&relative_candidate);
        log.write_line(format!(
            "relative_candidate={}",
            relative_candidate.display()
        ));
        log.write_line(format!(
            "absolute_candidate={}",
            absolute_candidate.display()
        ));
        assert_eq!(
            unix_socket_path_len(&relative_candidate),
            PORTABLE_UNIX_SOCKET_PATH_LIMIT - 1,
            "fixture must fit when incorrectly measured as relative; {}",
            log.failure_hint()
        );
        assert!(
            unix_socket_path_len(&absolute_candidate) >= PORTABLE_UNIX_SOCKET_PATH_LIMIT,
            "fixture's absolute stable path must require relocation; {}",
            log.failure_hint()
        );

        let _socket_dir = SocketDirEnvGuard::set(&relative_socket_base);
        let path = portable_socket_path(socket_file_name);
        log.write_line(format!("portable_path={}", path.display()));

        assert!(
            path.is_absolute(),
            "portable path must stabilize a relative base as absolute; {}",
            log.failure_hint()
        );
        assert!(
            !path.starts_with(current_dir.join(&relative_socket_base)),
            "absolute over-limit stable path must relocate; {}",
            log.failure_hint()
        );
        assert!(
            unix_socket_path_len(&path) < PORTABLE_UNIX_SOCKET_PATH_LIMIT,
            "relocated stable path must fit the byte budget; {}",
            log.failure_hint()
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn scoped_socket_path_preserves_short_socket_dir_and_cleans_up() {
        let _guard = ENV_LOCK.lock().expect("env lock");
        let mut log =
            SocketTestLog::new("scoped_socket_path_preserves_short_socket_dir_and_cleans_up");
        let root = tempfile::Builder::new()
            .prefix("ah-core-scoped-")
            .tempdir_in("/tmp")
            .expect("create short test root");
        let socket_base = canonical_socket_fixture_root(root.path()).join("sockets");
        std::fs::create_dir(&socket_base).expect("create short socket base");
        log.write_line(format!("socket_base={}", socket_base.display()));

        let _socket_dir = SocketDirEnvGuard::set(&socket_base);
        let first = ScopedSocketPath::new("rec-", "recorder.sock").unwrap_or_else(|error| {
            panic!(
                "allocate first scoped path: {error}; {}",
                log.failure_hint()
            )
        });
        let second = ScopedSocketPath::new("rec-", "recorder.sock").unwrap_or_else(|error| {
            panic!(
                "allocate second scoped path: {error}; {}",
                log.failure_hint()
            )
        });
        log.write_line(format!("first_path={}", first.path().display()));
        log.write_line(format!("second_path={}", second.path().display()));

        assert!(
            first.path().starts_with(&socket_base),
            "short complete path should preserve AH_SOCKET_DIR; {}",
            log.failure_hint()
        );
        assert_ne!(
            first.path(),
            second.path(),
            "concurrent scoped allocations must be unique; {}",
            log.failure_hint()
        );
        assert!(
            unix_socket_path_len(first.path()) < PORTABLE_UNIX_SOCKET_PATH_LIMIT,
            "scoped path should fit portable byte budget; {}",
            log.failure_hint()
        );
        let first_directory =
            first.path().parent().expect("scoped socket path parent").to_path_buf();
        let first_mode = std::fs::metadata(&first_directory)
            .expect("scoped directory metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(
            first_mode,
            0o700,
            "scoped directory must be owner-only; {}",
            log.failure_hint()
        );
        let socket_base_mode = std::fs::metadata(&socket_base)
            .expect("configured socket base metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(
            socket_base_mode,
            0o700,
            "configured socket base must be tightened to owner-only; {}",
            log.failure_hint()
        );

        drop(first);
        assert!(
            !first_directory.exists(),
            "dropping the scoped path should clean its directory; {}",
            log.failure_hint()
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn scoped_socket_path_rejects_invalid_components() {
        let mut log = SocketTestLog::new("scoped_socket_path_rejects_invalid_components");
        let invalid_components = [
            ("", "recorder.sock"),
            (".", "recorder.sock"),
            ("..", "recorder.sock"),
            ("nested/rec-", "recorder.sock"),
            ("rec-", "nested/recorder.sock"),
            ("rec-", "."),
            ("rec-", ".."),
            ("rec-", "recorder\0.sock"),
        ];

        for (directory_prefix, socket_file_name) in invalid_components {
            log.write_line(format!(
                "directory_prefix={directory_prefix:?} socket_file_name={socket_file_name:?}"
            ));
            let error = ScopedSocketPath::new(directory_prefix, socket_file_name)
                .expect_err("invalid path component should be rejected");
            assert_eq!(
                error.kind(),
                std::io::ErrorKind::InvalidInput,
                "invalid component should return InvalidInput; {}",
                log.failure_hint()
            );
        }
    }

    /// Verifies an occupied generated directory name is never reused as the
    /// scope, even when no random suffix is available to select another name.
    /// Production uses twelve random characters and `tempfile` retries a
    /// collision; the zero-character case deterministically exercises its
    /// fail-closed terminal collision behavior.
    ///
    /// @tag recorder
    /// @tag ipc
    /// @tag security
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn scoped_socket_path_refuses_to_reuse_colliding_directory() {
        let mut log = SocketTestLog::new("scoped_socket_path_refuses_to_reuse_colliding_directory");
        let root = tempfile::Builder::new()
            .prefix("ah-core-collision-")
            .tempdir_in("/tmp")
            .expect("create collision test root");
        let occupied = root.path().join("rec-");
        std::fs::create_dir(&occupied).expect("create colliding directory");
        let sentinel = occupied.join("sentinel");
        std::fs::write(&sentinel, b"owned by the existing directory")
            .expect("write collision sentinel");
        log.write_line(format!("occupied={}", occupied.display()));

        let error = create_scoped_socket_temp_dir(root.path(), "rec-", 0)
            .expect_err("an existing generated directory must not be reused");
        log.write_line(format!("allocation_error={error}"));

        assert_eq!(
            error.kind(),
            std::io::ErrorKind::AlreadyExists,
            "a terminal collision must remain an explicit error; {}",
            log.failure_hint()
        );
        assert!(
            sentinel.exists(),
            "collision handling must not alter the existing directory; {}",
            log.failure_hint()
        );
    }

    /// Verifies current-directory components are normalized before budgeting,
    /// validation, and allocation all use the resulting absolute path.
    ///
    /// @tag recorder
    /// @tag ipc
    /// @tag security
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn scoped_socket_path_normalizes_current_directory_components() {
        let _guard = ENV_LOCK.lock().expect("env lock");
        let mut log =
            SocketTestLog::new("scoped_socket_path_normalizes_current_directory_components");
        let root = tempfile::Builder::new()
            .prefix("ah-core-curdir-")
            .tempdir_in("/tmp")
            .expect("create current-directory test root");
        let socket_base = canonical_socket_fixture_root(root.path()).join("sockets");
        let configured_base = socket_base.join(".");
        log.write_line(format!("configured_base={}", configured_base.display()));

        let _socket_dir = SocketDirEnvGuard::set(&configured_base);
        let scoped = ScopedSocketPath::new("rec-", "recorder.sock").unwrap_or_else(|error| {
            panic!(
                "allocate through normalized current-directory component: {error}; {}",
                log.failure_hint()
            )
        });
        log.write_line(format!("scoped_path={}", scoped.path().display()));

        assert_eq!(
            scoped.path().parent().and_then(std::path::Path::parent),
            Some(socket_base.as_path()),
            "allocation must use the normalized base; {}",
            log.failure_hint()
        );
    }

    /// Verifies parent-directory components are rejected before their leading
    /// path can cause directories to be created outside the lexical base.
    ///
    /// @tag recorder
    /// @tag ipc
    /// @tag regression
    /// @tag security
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn scoped_socket_path_rejects_parent_directory_components_without_side_effects() {
        let _guard = ENV_LOCK.lock().expect("env lock");
        let mut log = SocketTestLog::new(
            "scoped_socket_path_rejects_parent_directory_components_without_side_effects",
        );
        let root = tempfile::Builder::new()
            .prefix("ah-core-parentdir-")
            .tempdir_in("/tmp")
            .expect("create parent-directory test root");
        let unwanted = root.path().join("must-not-be-created");
        let configured_base = unwanted.join("..").join("sockets");
        log.write_line(format!("configured_base={}", configured_base.display()));

        let _socket_dir = SocketDirEnvGuard::set(&configured_base);
        let error = ScopedSocketPath::new("rec-", "recorder.sock")
            .expect_err("parent-directory component must be rejected");
        log.write_line(format!("allocation_error={error}"));

        assert_eq!(
            error.kind(),
            std::io::ErrorKind::InvalidInput,
            "parent-directory rejection should be explicit; {}",
            log.failure_hint()
        );
        assert!(
            !unwanted.exists(),
            "rejected path must not create its leading component; {}",
            log.failure_hint()
        );
    }

    /// Verifies the preferred socket base is used for a 99-byte complete path,
    /// while a complete path at the conservative 100-byte bound is relocated.
    ///
    /// @tag recorder
    /// @tag ipc
    /// @tag regression
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn scoped_socket_path_honors_exact_portable_boundary() {
        let _guard = ENV_LOCK.lock().expect("env lock");
        let mut log = SocketTestLog::new("scoped_socket_path_honors_exact_portable_boundary");
        let root = tempfile::Builder::new()
            .prefix("ah-core-boundary-")
            .tempdir_in("/tmp")
            .expect("create boundary test root");
        // The budget is measured in raw bytes of the base production actually
        // resolves, and resolving `/tmp` to `/private/tmp` lengthens it. Derive
        // the boundary component from the resolved root so the fixture lands on
        // the exact 99- and 100-byte complete paths production will budget.
        let root_path = canonical_socket_fixture_root(root.path());
        let eventual_relative = scoped_socket_relative_path("rec-", "recorder.sock");

        for (complete_path_len, expect_preferred_base) in [
            (PORTABLE_UNIX_SOCKET_PATH_LIMIT - 1, true),
            (PORTABLE_UNIX_SOCKET_PATH_LIMIT, false),
        ] {
            let component_len = complete_path_len
                .checked_sub(
                    unix_socket_path_len(&root_path) + unix_socket_path_len(&eventual_relative) + 2,
                )
                .expect("short resolved test root leaves room for a boundary component");
            let socket_base = root_path.join("b".repeat(component_len));
            std::fs::create_dir(&socket_base).expect("create boundary socket base");
            let complete_candidate = socket_base.join(&eventual_relative);
            log.write_line(format!(
                "complete_path_len={complete_path_len} complete_candidate={}",
                complete_candidate.display()
            ));
            assert_eq!(
                unix_socket_path_len(&complete_candidate),
                complete_path_len,
                "fixture must reach the requested complete path length; {}",
                log.failure_hint()
            );

            let _socket_dir = SocketDirEnvGuard::set(&socket_base);
            let scoped = ScopedSocketPath::new("rec-", "recorder.sock").unwrap_or_else(|error| {
                panic!(
                    "allocate exact-boundary scoped path: {error}; {}",
                    log.failure_hint()
                )
            });
            log.write_line(format!("scoped_path={}", scoped.path().display()));

            assert_eq!(
                scoped.path().starts_with(&socket_base),
                expect_preferred_base,
                "incorrect base selection at {complete_path_len} bytes; {}",
                log.failure_hint()
            );
            assert!(
                unix_socket_path_len(scoped.path()) < PORTABLE_UNIX_SOCKET_PATH_LIMIT,
                "allocated path must remain below the portable bound; {}",
                log.failure_hint()
            );
        }
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn scoped_socket_path_relocates_near_limit_socket_dir_by_raw_bytes() {
        let _guard = ENV_LOCK.lock().expect("env lock");
        let mut log =
            SocketTestLog::new("scoped_socket_path_relocates_near_limit_socket_dir_by_raw_bytes");
        let root = tempfile::Builder::new()
            .prefix("ah-core-near-")
            .tempdir_in("/tmp")
            .expect("create near-limit test root");
        let socket_file_name = "recorder.sock";
        let component_byte_len = (PORTABLE_UNIX_SOCKET_PATH_LIMIT - 1)
            .checked_sub(unix_socket_path_len(root.path()) + socket_file_name.len() + 2)
            .expect("short /tmp test root leaves room for a path component");
        let mut component = "é".repeat(component_byte_len / 2);
        if !component_byte_len.is_multiple_of(2) {
            component.push('x');
        }
        assert_eq!(component.len(), component_byte_len);
        let socket_base = root.path().join(component);
        std::fs::create_dir(&socket_base).expect("create near-limit socket base");
        let direct_candidate = socket_base.join(socket_file_name);
        log.write_line(format!("socket_base={}", socket_base.display()));
        log.write_line(format!("direct_candidate={}", direct_candidate.display()));
        log.write_line(format!(
            "direct_candidate_bytes={}",
            direct_candidate.as_os_str().as_bytes().len()
        ));
        assert_eq!(
            unix_socket_path_len(&direct_candidate),
            PORTABLE_UNIX_SOCKET_PATH_LIMIT - 1,
            "fixture must put the direct candidate just below the byte limit; {}",
            log.failure_hint()
        );

        let _socket_dir = SocketDirEnvGuard::set(&socket_base);
        let scoped = ScopedSocketPath::new("rec-", socket_file_name).unwrap_or_else(|error| {
            panic!(
                "allocate near-limit scoped path: {error}; {}",
                log.failure_hint()
            )
        });
        log.write_line(format!("scoped_path={}", scoped.path().display()));

        assert!(
            !scoped.path().starts_with(&socket_base),
            "the complete nested path should relocate even though the direct candidate fits; {}",
            log.failure_hint()
        );
        assert!(
            unix_socket_path_len(scoped.path()) < PORTABLE_UNIX_SOCKET_PATH_LIMIT,
            "relocated scoped path should fit the portable byte budget; {}",
            log.failure_hint()
        );
    }

    /// Verifies a non-UTF-8 `AH_SOCKET_DIR` is retained as an OS path rather
    /// than being discarded or passed through a lossy string conversion.
    ///
    /// @tag recorder
    /// @tag ipc
    /// @tag regression
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn configured_socket_dir_preserves_non_utf8_path_bytes() {
        let _guard = ENV_LOCK.lock().expect("env lock");
        let mut log = SocketTestLog::new("configured_socket_dir_preserves_non_utf8_path_bytes");
        let component = std::ffi::OsString::from_vec(vec![b's', b'o', b'c', b'k', b'-', 0xff]);
        let socket_base = std::path::PathBuf::from("/tmp").join(component);
        log.write_line(format!("socket_base={}", socket_base.display()));

        let _socket_dir = SocketDirEnvGuard::set(&socket_base);
        let configured = configured_socket_dir();
        log.write_line(format!("configured={}", configured.display()));

        assert_eq!(
            configured,
            socket_base,
            "configured socket path bytes must be preserved exactly; {}",
            log.failure_hint()
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn scoped_socket_path_budgets_relative_socket_dir_as_absolute() {
        let _guard = ENV_LOCK.lock().expect("env lock");
        let mut log =
            SocketTestLog::new("scoped_socket_path_budgets_relative_socket_dir_as_absolute");
        let current_dir = std::env::current_dir().expect("current directory");
        let root = tempfile::Builder::new()
            .prefix("ah-core-relative-")
            .tempdir_in(&current_dir)
            .expect("create relative test root");
        let relative_root = root
            .path()
            .strip_prefix(&current_dir)
            .expect("tempfile returns a child of the current directory");
        let eventual_relative = scoped_socket_relative_path("rec-", "recorder.sock");
        let component_len = (PORTABLE_UNIX_SOCKET_PATH_LIMIT - 1)
            .checked_sub(
                unix_socket_path_len(relative_root) + unix_socket_path_len(&eventual_relative) + 2,
            )
            .expect("relative test root leaves room for a path component");
        let relative_socket_base = relative_root.join("r".repeat(component_len));
        std::fs::create_dir(current_dir.join(&relative_socket_base))
            .expect("create relative socket base");
        let relative_candidate = relative_socket_base.join(&eventual_relative);
        let absolute_candidate = current_dir.join(&relative_candidate);
        log.write_line(format!(
            "relative_candidate={}",
            relative_candidate.display()
        ));
        log.write_line(format!(
            "absolute_candidate={}",
            absolute_candidate.display()
        ));
        assert_eq!(
            unix_socket_path_len(&relative_candidate),
            PORTABLE_UNIX_SOCKET_PATH_LIMIT - 1,
            "fixture must fit when incorrectly measured as relative; {}",
            log.failure_hint()
        );
        assert!(
            unix_socket_path_len(&absolute_candidate) >= PORTABLE_UNIX_SOCKET_PATH_LIMIT,
            "fixture's actual absolute path must require relocation; {}",
            log.failure_hint()
        );

        let _socket_dir = SocketDirEnvGuard::set(&relative_socket_base);
        let scoped = ScopedSocketPath::new("rec-", "recorder.sock").unwrap_or_else(|error| {
            panic!(
                "allocate relative scoped path: {error}; {}",
                log.failure_hint()
            )
        });
        log.write_line(format!("scoped_path={}", scoped.path().display()));

        assert!(
            !scoped.path().starts_with(current_dir.join(&relative_socket_base)),
            "absolute over-limit path must relocate; {}",
            log.failure_hint()
        );
        assert!(
            unix_socket_path_len(scoped.path()) < PORTABLE_UNIX_SOCKET_PATH_LIMIT,
            "relocated absolute path must fit the byte budget; {}",
            log.failure_hint()
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn scoped_socket_path_does_not_use_predictable_shared_fallback() {
        struct SymlinkCleanup(std::path::PathBuf);

        impl Drop for SymlinkCleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(&self.0);
            }
        }

        let _guard = ENV_LOCK.lock().expect("env lock");
        let mut log =
            SocketTestLog::new("scoped_socket_path_does_not_use_predictable_shared_fallback");
        let root = tempfile::tempdir().expect("create long-base test root");
        let socket_base = root.path().join("long-socket-base-".repeat(8));
        let predictable_fallback = short_socket_dir_for_base(&socket_base);
        let hostile_target = root.path().join("hostile-fallback-target");
        std::fs::create_dir(&hostile_target).expect("create hostile fallback target");
        if std::fs::symlink_metadata(&predictable_fallback).is_ok() {
            panic!(
                "unique fallback fixture unexpectedly exists: {}; {}",
                predictable_fallback.display(),
                log.failure_hint()
            );
        }
        std::os::unix::fs::symlink(&hostile_target, &predictable_fallback)
            .expect("pre-create predictable fallback symlink");
        let _symlink_cleanup = SymlinkCleanup(predictable_fallback.clone());
        log.write_line(format!("socket_base={}", socket_base.display()));
        log.write_line(format!(
            "predictable_fallback={}",
            predictable_fallback.display()
        ));

        let _socket_dir = SocketDirEnvGuard::set(&socket_base);
        let scoped = ScopedSocketPath::new("rec-", "recorder.sock").unwrap_or_else(|error| {
            panic!(
                "allocate securely relocated scoped path: {error}; {}",
                log.failure_hint()
            )
        });
        log.write_line(format!("scoped_path={}", scoped.path().display()));

        assert_ne!(
            scoped.path().parent().and_then(|parent| parent.parent()),
            Some(predictable_fallback.as_path()),
            "scoped sockets must not traverse the predictable shared fallback; {}",
            log.failure_hint()
        );
        let canonical_temp_dir =
            std::fs::canonicalize("/tmp").expect("canonical system temp directory");
        let canonical_temp_mode_before = std::fs::symlink_metadata(&canonical_temp_dir)
            .expect("canonical temp directory metadata")
            .permissions()
            .mode()
            & 0o7777;
        assert_eq!(
            scoped.path().parent().and_then(|parent| parent.parent()),
            Some(canonical_temp_dir.as_path()),
            "relocation should atomically create the private child directly under /tmp; {}",
            log.failure_hint()
        );
        let canonical_temp_metadata = std::fs::symlink_metadata(&canonical_temp_dir)
            .expect("canonical temp directory metadata after allocation");
        assert!(
            is_shared_sticky_directory(&canonical_temp_metadata),
            "canonical /tmp must remain an accepted shared sticky base; {}",
            log.failure_hint()
        );
        assert_eq!(
            canonical_temp_metadata.permissions().mode() & 0o7777,
            canonical_temp_mode_before,
            "scoped allocation must not harden canonical /tmp itself; {}",
            log.failure_hint()
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn scoped_socket_path_rejects_symlink_socket_base() {
        let _guard = ENV_LOCK.lock().expect("env lock");
        let mut log = SocketTestLog::new("scoped_socket_path_rejects_symlink_socket_base");
        let root = tempfile::Builder::new()
            .prefix("ah-core-symlink-")
            .tempdir_in("/tmp")
            .expect("create symlink-base test root");
        let real_base = root.path().join("real-base");
        let symlink_component = root.path().join("socket-base-link");
        let socket_base = symlink_component.join("nested-base");
        std::fs::create_dir(&real_base).expect("create real socket base");
        std::os::unix::fs::symlink(&real_base, &symlink_component)
            .expect("create socket-base symlink");
        log.write_line(format!("real_base={}", real_base.display()));
        log.write_line(format!("symlink_component={}", symlink_component.display()));
        log.write_line(format!("socket_base={}", socket_base.display()));

        let _socket_dir = SocketDirEnvGuard::set(&socket_base);
        let error = ScopedSocketPath::new("rec-", "recorder.sock")
            .expect_err("symlink socket base component must be rejected");
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::InvalidInput,
            "symlink rejection should be explicit; {}",
            log.failure_hint()
        );
    }

    /// Verifies an `AlreadyExists` result is followed by inspection of the
    /// winning entry and never treated as proof that a directory was created.
    ///
    /// @tag recorder
    /// @tag ipc
    /// @tag regression
    /// @tag security
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn scoped_socket_path_revalidates_already_exists_race_winner() {
        let mut log =
            SocketTestLog::new("scoped_socket_path_revalidates_already_exists_race_winner");
        let root = tempfile::Builder::new()
            .prefix("ah-core-create-race-")
            .tempdir_in("/tmp")
            .expect("create race test root");
        let real_directory = root.path().join("real-directory");
        let raced_path = root.path().join("raced-directory");
        std::fs::create_dir(&real_directory).expect("create race symlink target");
        std::os::unix::fs::symlink(&real_directory, &raced_path)
            .expect("install race-winning symlink");
        log.write_line(format!("raced_path={}", raced_path.display()));

        let error =
            create_and_validate_scoped_socket_directory(&raced_path, unsafe { libc::geteuid() })
                .expect_err("an AlreadyExists symlink winner must be rejected");
        log.write_line(format!("validation_error={error}"));

        assert_eq!(
            error.kind(),
            std::io::ErrorKind::InvalidInput,
            "race winner must be revalidated as the directory entry itself; {}",
            log.failure_hint()
        );
        assert!(
            std::fs::symlink_metadata(&raced_path)
                .expect("race-winning entry metadata")
                .file_type()
                .is_symlink(),
            "race validation must not follow or replace the symlink; {}",
            log.failure_hint()
        );
    }

    /// Verifies a regular file in the selected base path is rejected rather
    /// than trusted or replaced during top-down validation.
    ///
    /// @tag recorder
    /// @tag ipc
    /// @tag security
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn scoped_socket_path_rejects_non_directory_ancestor() {
        let _guard = ENV_LOCK.lock().expect("env lock");
        let mut log = SocketTestLog::new("scoped_socket_path_rejects_non_directory_ancestor");
        let root = tempfile::Builder::new()
            .prefix("ah-core-file-ancestor-")
            .tempdir_in("/tmp")
            .expect("create file-ancestor test root");
        let file_ancestor = root.path().join("not-a-directory");
        let socket_base = file_ancestor.join("sockets");
        std::fs::write(&file_ancestor, b"regular file").expect("create regular-file ancestor");
        log.write_line(format!("file_ancestor={}", file_ancestor.display()));

        let _socket_dir = SocketDirEnvGuard::set(&socket_base);
        let error = ScopedSocketPath::new("rec-", "recorder.sock")
            .expect_err("regular-file ancestor must be rejected");
        log.write_line(format!("allocation_error={error}"));

        assert_eq!(
            error.kind(),
            std::io::ErrorKind::InvalidInput,
            "non-directory rejection should be explicit; {}",
            log.failure_hint()
        );
    }

    /// Verifies group writability is rejected independently of world
    /// writability when the sticky bit is absent.
    ///
    /// @tag recorder
    /// @tag ipc
    /// @tag regression
    /// @tag security
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn scoped_socket_path_rejects_non_sticky_group_writable_ancestor() {
        let _guard = ENV_LOCK.lock().expect("env lock");
        let mut log =
            SocketTestLog::new("scoped_socket_path_rejects_non_sticky_group_writable_ancestor");
        let writable_ancestor = tempfile::Builder::new()
            .prefix("ah-core-group-writable-")
            .tempdir_in("/tmp")
            .expect("create group-writable test root");
        let socket_base = writable_ancestor.path().join("sockets");
        std::fs::create_dir(&socket_base).expect("create protected socket base");
        let _permissions = PermissionRestoreGuard::set_mode(writable_ancestor.path(), 0o770);
        let ancestor_metadata = std::fs::symlink_metadata(writable_ancestor.path())
            .expect("read group-writable ancestor metadata");
        log.write_line(format!(
            "writable_ancestor={} uid={} mode={:o}",
            writable_ancestor.path().display(),
            ancestor_metadata.uid(),
            ancestor_metadata.permissions().mode() & 0o7777
        ));

        let _socket_dir = SocketDirEnvGuard::set(&socket_base);
        let error = ScopedSocketPath::new("rec-", "recorder.sock")
            .expect_err("non-sticky group-writable ancestor must be rejected");
        log.write_line(format!("allocation_error={error}"));

        assert_eq!(
            error.kind(),
            std::io::ErrorKind::PermissionDenied,
            "unsafe group-writable ancestor must return PermissionDenied; {}",
            log.failure_hint()
        );
    }

    /// Verifies a current-user-owned writable ancestor cannot be made trusted
    /// merely by securing the final configured socket directory.
    ///
    /// @tag recorder
    /// @tag ipc
    /// @tag regression
    /// @tag security
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn scoped_socket_path_rejects_non_sticky_world_writable_ancestor() {
        let _guard = ENV_LOCK.lock().expect("env lock");
        let mut log =
            SocketTestLog::new("scoped_socket_path_rejects_non_sticky_world_writable_ancestor");
        let writable_ancestor = tempfile::Builder::new()
            .prefix("ah-core-writable-ancestor-")
            .tempdir_in("/tmp")
            .expect("create writable-ancestor test root");
        let socket_base = writable_ancestor.path().join("sockets");
        std::fs::create_dir(&socket_base).expect("create protected socket base");
        let _permissions = PermissionRestoreGuard::set_mode(writable_ancestor.path(), 0o777);
        let ancestor_metadata = std::fs::symlink_metadata(writable_ancestor.path())
            .expect("read writable ancestor metadata");
        log.write_line(format!(
            "writable_ancestor={} uid={} mode={:o}",
            writable_ancestor.path().display(),
            ancestor_metadata.uid(),
            ancestor_metadata.permissions().mode() & 0o7777
        ));
        log.write_line(format!("socket_base={}", socket_base.display()));
        assert_eq!(
            ancestor_metadata.uid(),
            unsafe { libc::geteuid() },
            "fixture ancestor must be owned by the effective user; {}",
            log.failure_hint()
        );
        assert_eq!(
            ancestor_metadata.permissions().mode() & 0o1777,
            0o777,
            "fixture ancestor must be non-sticky and world-writable; {}",
            log.failure_hint()
        );

        let _socket_dir = SocketDirEnvGuard::set(&socket_base);
        let error = match ScopedSocketPath::new("rec-", "recorder.sock") {
            Ok(scoped) => panic!(
                "non-sticky world-writable ancestor was accepted at {}; {}",
                scoped.path().display(),
                log.failure_hint()
            ),
            Err(error) => error,
        };
        log.write_line(format!("allocation_error={error}"));

        assert_eq!(
            error.kind(),
            std::io::ErrorKind::PermissionDenied,
            "unsafe ancestor must be rejected with PermissionDenied; {}",
            log.failure_hint()
        );
    }

    /// A daemon given its own `AH_HOME` binds its task-manager socket below
    /// it, in `run/` (AD-AREQ10), like its PID file and control socket, unless
    /// `AH_SOCKET_DIR` names the socket directory. Fails if the default stays
    /// the per-user path under an `AH_HOME`: such a daemon then unlinks and
    /// takes over the per-user daemon's socket (issue
    /// `2026-11-17-a-daemon-started-under-another-ah-home-takes-over-the-per-user-task-manager-socket-so-new-sessions-never-reach-the-hub`).
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn task_manager_socket_path_follows_ah_home_unless_a_socket_dir_is_given() {
        let _guard = ENV_LOCK.lock().expect("env lock");
        let saved_home = std::env::var_os("AH_HOME");
        let saved_socket_dir = std::env::var_os("AH_SOCKET_DIR");
        let ah_home = tempfile::tempdir_in("/tmp").expect("tempdir");
        let socket_dir = tempfile::tempdir_in("/tmp").expect("tempdir");

        std::env::remove_var("AH_SOCKET_DIR");
        std::env::set_var("AH_HOME", ah_home.path());
        let under_home = task_manager_socket_path();

        std::env::set_var("AH_SOCKET_DIR", socket_dir.path());
        let under_socket_dir = task_manager_socket_path();

        std::env::remove_var("AH_SOCKET_DIR");
        std::env::set_var("AH_HOME", "");
        let empty_home = task_manager_socket_path();
        std::env::remove_var("AH_HOME");
        let per_user = task_manager_socket_path();

        match saved_home {
            Some(value) => std::env::set_var("AH_HOME", value),
            None => std::env::remove_var("AH_HOME"),
        }
        match saved_socket_dir {
            Some(value) => std::env::set_var("AH_SOCKET_DIR", value),
            None => std::env::remove_var("AH_SOCKET_DIR"),
        }

        assert_eq!(
            under_home,
            ah_home.path().join("run").join("task-manager").join("task-manager.sock"),
            "an AH_HOME without AH_SOCKET_DIR scopes the socket, in run/task-manager/"
        );
        assert_ne!(
            under_home, per_user,
            "the AH_HOME socket is not the per-user one"
        );
        assert_eq!(
            under_socket_dir,
            portable_socket_path_in(socket_dir.path(), "task-manager.sock"),
            "AH_SOCKET_DIR wins over AH_HOME"
        );
        assert_eq!(empty_home, per_user, "an empty AH_HOME is no AH_HOME");
    }

    /// AD-AREQ10: a client of an `AH_HOME` daemon tries `run/` first and then
    /// the transition path `$AH_HOME/task-manager.sock`, which a daemon that
    /// predates `run/` serves alone; `AH_SOCKET_DIR` still names the one
    /// directory, and without an `AH_HOME` there is one candidate as before.
    /// Pure: the environment is passed in.
    ///
    /// @spec specs/Auto-Daemonization.md#sockets-and-ports
    #[cfg(unix)]
    #[test]
    fn ah_home_task_manager_sockets_put_run_first_then_the_transition_path() {
        let vars = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| std::ffi::OsString::from(value))
            }
        };
        let layout = ah_home_task_manager_sockets_from(vars(&[("AH_HOME", "/h/ah-home")]))
            .expect("an AH_HOME layout");
        assert_eq!(
            layout.candidates(),
            vec![
                std::path::PathBuf::from("/h/ah-home/run/task-manager/task-manager.sock"),
                std::path::PathBuf::from("/h/ah-home/task-manager.sock"),
            ],
            "run/ first, then the transition path"
        );
        assert_eq!(
            ah_home_task_manager_sockets_from(vars(&[
                ("AH_HOME", "/h/ah-home"),
                ("AH_SOCKET_DIR", "/s"),
            ])),
            None,
            "AH_SOCKET_DIR still names the directory"
        );
        assert_eq!(
            ah_home_task_manager_sockets_from(vars(&[("AH_HOME", "")])),
            None,
            "an empty AH_HOME is no AH_HOME"
        );
        assert_eq!(ah_home_task_manager_sockets_from(vars(&[])), None);
    }

    /// AD-AREQ10 and AQ7 (a): a `run/` socket path that does not fit
    /// `sun_path` (104 bytes on macOS, 108 on Linux) is never used: under a
    /// deep `AH_HOME` there is no layout, and the daemon and every client use
    /// the transition path `$AH_HOME/task-manager.sock` alone, by the same
    /// rule, so a client looks where the daemon bound. `AH_SOCKET_DIR` still
    /// wins. The `AH_HOME` is a deep "Library/Application Support"-like path
    /// sized so that only the `run/task-manager/` path is too long.
    ///
    /// @spec specs/Auto-Daemonization.md#sockets-and-ports
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn a_run_socket_path_too_long_for_sun_path_falls_back_to_the_transition_path() {
        let _guard = ENV_LOCK.lock().expect("env lock");
        let scratch = tempfile::tempdir_in("/tmp").expect("tempdir");
        // `/run/task-manager` is 17 bytes more than the transition path.
        let base = scratch.path().join("Library").join("Application Support");
        let fixed = base.join("agent-harbor-").join(TASK_MANAGER_SOCKET_FILE);
        let pad = UNIX_SOCKET_PATH_SIZE - 1 - unix_socket_bound_len(&fixed) - 5;
        let ah_home = base.join(format!("agent-harbor-{}", "x".repeat(pad)));
        let layout = AhHomeTaskManagerSockets::of(&ah_home);
        assert!(
            unix_socket_path_fits(&layout.legacy) && !unix_socket_path_fits(&layout.run),
            "precondition: legacy {} bytes fits, run {} bytes does not (limit {})",
            unix_socket_bound_len(&layout.legacy),
            unix_socket_bound_len(&layout.run),
            UNIX_SOCKET_PATH_SIZE
        );
        let home = ah_home.clone().into_os_string();
        assert_eq!(
            ah_home_task_manager_sockets_from(|name| (name == "AH_HOME").then(|| home.clone())),
            None,
            "no run/ layout when its path does not fit"
        );

        let names = ["AH_HOME", "AH_SOCKET_DIR"];
        let saved: Vec<_> = names.iter().map(|name| (*name, std::env::var_os(name))).collect();
        std::env::remove_var("AH_SOCKET_DIR");
        std::env::set_var("AH_HOME", &ah_home);
        let path = task_manager_socket_path();
        let candidates = task_manager_socket_candidates();
        let paths =
            daemon_task_manager_socket_paths(&path, ah_home_task_manager_sockets().as_ref());
        for (name, value) in saved {
            match value {
                Some(value) => std::env::set_var(name, value),
                None => std::env::remove_var(name),
            }
        }
        assert_eq!(path, layout.legacy, "the default is the transition path");
        assert_eq!(
            candidates,
            vec![layout.legacy.clone()],
            "a client tries it alone"
        );
        assert_eq!(
            paths,
            vec![layout.legacy.clone()],
            "a daemon binds it alone"
        );
        let error = unix_socket_path_too_long(&layout.run).to_string();
        assert!(
            error.contains(&layout.run.display().to_string())
                && error.contains(&UNIX_SOCKET_PATH_SIZE.to_string()),
            "the error names the path and the limit: {error}"
        );
    }

    /// The macOS per-user temporary directory (`confstr(_CS_DARWIN_USER_TEMP_DIR)`,
    /// what `TMPDIR` is outside a test run: `/var/folders/<xx>/<yy>/T/`).
    #[cfg(target_os = "macos")]
    fn darwin_user_temp_dir() -> Option<std::path::PathBuf> {
        use std::os::unix::ffi::OsStrExt as _;
        let mut buf = vec![0u8; 1024];
        // SAFETY: confstr writes at most `buf.len()` bytes, NUL included.
        let len = unsafe {
            libc::confstr(
                libc::_CS_DARWIN_USER_TEMP_DIR,
                buf.as_mut_ptr().cast(),
                buf.len(),
            )
        };
        if len == 0 || len > buf.len() {
            return None;
        }
        buf.truncate(len - 1);
        Some(std::path::PathBuf::from(std::ffi::OsStr::from_bytes(&buf)))
    }

    /// AD-AREQ10 and AQ7 (a), from Live-Upgrades (LU-M7): a temporary
    /// `AH_HOME` as a test or a desktop app makes one on macOS, in
    /// `/var/folders/<xx>/<yy>/T/<random>/ah-home`. The daemon and a client
    /// agree on the path by the `sun_path` rule, and the socket really binds
    /// and accepts a connection there: the `run/task-manager/` path when it
    /// fits (104 bytes on macOS), else the transition path.
    ///
    /// On macOS the real per-user temporary directory is used when it is a
    /// `/var/folders/…/T/` one; elsewhere (and if it is not), a scratch
    /// directory under `/tmp` padded to the same depth, 48 bytes, as
    /// `/var/folders/xx/<30 characters>/T` is. The test log names which.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn a_var_folders_temporary_ah_home_binds_where_the_rule_says() {
        let _guard = ENV_LOCK.lock().expect("env lock");
        let scratch = tempfile::tempdir_in("/tmp").expect("tempdir");
        #[cfg(target_os = "macos")]
        let real =
            darwin_user_temp_dir().filter(|dir| dir.starts_with("/var/folders") && dir.is_dir());
        #[cfg(not(target_os = "macos"))]
        let real: Option<std::path::PathBuf> = None;
        let (base, which) = match real {
            Some(dir) => (dir, "the real DARWIN_USER_TEMP_DIR"),
            None => {
                let fixed = unix_socket_bound_len(&scratch.path().join("vf").join("T")) + 1;
                let pad = 48usize.saturating_sub(fixed).max(1);
                let dir = scratch.path().join("vf").join("f".repeat(pad)).join("T");
                std::fs::create_dir_all(&dir).expect("mimic");
                (dir, "a scratch directory of /var/folders depth")
            }
        };
        let home_parent = tempfile::Builder::new().tempdir_in(&base).expect("temporary AH_HOME");
        let ah_home = home_parent.path().join("ah-home");
        std::fs::create_dir_all(&ah_home).expect("AH_HOME");
        let layout = AhHomeTaskManagerSockets::of(&ah_home);

        let names = ["AH_HOME", "AH_SOCKET_DIR"];
        let saved: Vec<_> = names.iter().map(|name| (*name, std::env::var_os(name))).collect();
        std::env::remove_var("AH_SOCKET_DIR");
        std::env::set_var("AH_HOME", &ah_home);
        let path = task_manager_socket_path();
        let candidates = task_manager_socket_candidates();
        let bound =
            daemon_task_manager_socket_paths(&path, ah_home_task_manager_sockets().as_ref());
        for (name, value) in saved {
            match value {
                Some(value) => std::env::set_var(name, value),
                None => std::env::remove_var(name),
            }
        }
        // Which directory was used, for the test's captured output (the
        // print macros are reserved, `specs/Logging-Guidelines.md`).
        let _ = writeln!(
            std::io::stderr().lock(),
            "using {which}: {}; run path {} bytes, transition path {} bytes, limit {}",
            base.display(),
            unix_socket_bound_len(&layout.run),
            unix_socket_bound_len(&layout.legacy),
            UNIX_SOCKET_PATH_SIZE
        );
        let fits = unix_socket_path_fits(&layout.run);
        let expected = if fits { &layout.run } else { &layout.legacy };
        assert_eq!(
            &path, expected,
            "{which}: the default socket follows the rule"
        );
        assert_eq!(
            candidates.first(),
            Some(expected),
            "a client tries it first"
        );
        assert_eq!(bound.first(), Some(expected), "and a daemon binds it");
        if fits {
            ensure_private_socket_dir(layout.run.parent().unwrap()).expect("leaf");
        }
        let listener = std::os::unix::net::UnixListener::bind(&path)
            .unwrap_or_else(|error| panic!("{which}: bind {}: {error}", path.display()));
        std::os::unix::net::UnixStream::connect(&path)
            .unwrap_or_else(|error| panic!("{which}: connect {}: {error}", path.display()));
        drop(listener);
    }

    /// AD-AREQ10 and AQ7 (b): the task-manager socket's leaf directory is
    /// created owner-only (`0700`); an existing one is accepted only as a
    /// real directory this user owns with mode exactly `0700`. One with a
    /// wider mode, a symbolic link in its place, or one another user owns is
    /// refused, never tightened. Real directories, except for the owner,
    /// which a test cannot give another user's id without privileges: that
    /// decision is checked through [`check_private_socket_dir`], the function
    /// [`ensure_private_socket_dir`] applies to what it finds.
    ///
    /// @spec specs/Auto-Daemonization.md#sockets-and-ports
    #[cfg(unix)]
    #[test]
    fn the_task_manager_socket_directory_is_created_private_and_a_loose_one_is_refused() {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
        let scratch = tempfile::tempdir_in("/tmp").expect("tempdir");
        let leaf = scratch.path().join("ah-home").join("run").join("task-manager");
        ensure_private_socket_dir(&leaf).expect("created");
        let metadata = std::fs::metadata(&leaf).expect("leaf");
        assert_eq!(
            metadata.permissions().mode() & 0o7777,
            0o700,
            "created 0700"
        );
        ensure_private_socket_dir(&leaf).expect("an existing private one is accepted");

        std::fs::set_permissions(&leaf, std::fs::Permissions::from_mode(0o755)).unwrap();
        let error = ensure_private_socket_dir(&leaf).expect_err("a 0755 directory is refused");
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::PermissionDenied,
            "{error}"
        );
        assert!(error.to_string().contains("755"), "{error}");
        assert_eq!(
            std::fs::metadata(&leaf).unwrap().permissions().mode() & 0o7777,
            0o755,
            "refused, not tightened"
        );

        let elsewhere = scratch.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        std::fs::set_permissions(&elsewhere, std::fs::Permissions::from_mode(0o700)).unwrap();
        let linked = scratch.path().join("linked");
        std::os::unix::fs::symlink(&elsewhere, &linked).unwrap();
        assert!(
            ensure_private_socket_dir(&linked).is_err(),
            "a symbolic link is refused"
        );

        let own = metadata.uid();
        let other = own.wrapping_add(1);
        assert!(check_private_socket_dir(&leaf, true, own, 0o40700, own).is_ok());
        let error = check_private_socket_dir(&leaf, true, other, 0o40700, own)
            .expect_err("another user's directory is refused");
        assert!(
            error.to_string().contains(&format!("uid {other}")),
            "{error}"
        );
        assert!(check_private_socket_dir(&leaf, true, own, 0o40750, own).is_err());
        assert!(check_private_socket_dir(&leaf, true, own, 0o41700, own).is_err());
    }

    /// AD-AREQ10: a client handed an `AH_HOME` daemon's `run/` socket falls
    /// back to the transition path; a client handed any other socket (the
    /// transition path itself, which every daemon of the home serves, or a
    /// socket of another directory) tries only that one.
    ///
    /// @spec specs/Auto-Daemonization.md#sockets-and-ports
    #[cfg(unix)]
    #[test]
    fn only_the_run_socket_falls_back_to_the_transition_path() {
        let layout = AhHomeTaskManagerSockets::of(std::path::Path::new("/h/ah-home"));
        assert_eq!(
            task_manager_socket_fallbacks_in(&layout.run, Some(&layout)),
            vec![layout.run.clone(), layout.legacy.clone()]
        );
        assert_eq!(
            task_manager_socket_fallbacks_in(&layout.legacy, Some(&layout)),
            vec![layout.legacy.clone()]
        );
        let other = std::path::PathBuf::from("/s/run/task-manager.sock");
        assert_eq!(
            task_manager_socket_fallbacks_in(&other, Some(&layout)),
            vec![other.clone()],
            "a run/ directory of another root is not the AH_HOME daemon's"
        );
        assert_eq!(
            task_manager_socket_fallbacks_in(&layout.run, None),
            vec![layout.run.clone()],
            "no AH_HOME layout: no fallback"
        );
    }

    /// AD-AREQ10: a daemon configured with either socket of its `AH_HOME`
    /// layout binds both, `run/` first, so a successor handed the transition
    /// path by a predecessor that predates `run/` (or a cold start by an older
    /// recorder) also binds `run/`; any other path is bound alone.
    ///
    /// @spec specs/Auto-Daemonization.md#sockets-and-ports
    #[cfg(unix)]
    #[test]
    fn a_daemon_given_either_ah_home_socket_binds_both() {
        let layout = AhHomeTaskManagerSockets::of(std::path::Path::new("/h/ah-home"));
        let both = vec![layout.run.clone(), layout.legacy.clone()];
        assert_eq!(
            daemon_task_manager_socket_paths(&layout.legacy, Some(&layout)),
            both,
            "the transition path a predecessor names: both"
        );
        assert_eq!(
            daemon_task_manager_socket_paths(&layout.run, Some(&layout)),
            both,
            "the default run/ path: both"
        );
        let custom = std::path::PathBuf::from("/h/custom/tm.sock");
        assert_eq!(
            daemon_task_manager_socket_paths(&custom, Some(&layout)),
            vec![custom.clone()],
            "a custom --task-manager-sock: alone"
        );
        assert_eq!(
            daemon_task_manager_socket_paths(&layout.legacy, None),
            vec![layout.legacy.clone()],
            "no AH_HOME layout (AH_SOCKET_DIR set): the path alone"
        );
    }

    /// AD-AREQ10 fallback order, against real Unix sockets: a client tries
    /// `run/` and then the transition path. It connects to `run/` when a
    /// daemon serves it; to the transition path when only that is served (a
    /// daemon that predates `run/`); and to the transition path, within the
    /// probe budget, when `run/` listens but nobody accepts on it (a socket an
    /// in-place exec passed to an image that did not take it), which a bare
    /// connect would not notice.
    ///
    /// No mocks: the "daemons" are real listeners on real paths; the one that
    /// accepts reads the opening frame and closes the connection, as an older
    /// daemon does on an opening frame it does not expect.
    ///
    /// @spec specs/Auto-Daemonization.md#sockets-and-ports
    #[cfg(unix)]
    #[tokio::test]
    async fn a_client_falls_back_from_run_to_the_transition_path() {
        let ah_home = tempfile::tempdir_in("/tmp").expect("tempdir");
        let layout = AhHomeTaskManagerSockets::of(ah_home.path());
        std::fs::create_dir_all(layout.run.parent().expect("run/")).expect("run/");
        let budget = std::time::Duration::from_millis(500);
        let serve = |path: &std::path::Path| {
            let listener = std::os::unix::net::UnixListener::bind(path).expect("bind");
            std::thread::spawn(move || {
                // Read the opening frame, then close, as a daemon that does
                // not expect it does.
                for mut stream in listener.incoming().flatten() {
                    use std::io::Read as _;
                    let mut frame = [0u8; 64];
                    let _ = stream.read(&mut frame);
                }
            });
        };

        // Only the transition path: an older daemon.
        serve(&layout.legacy);
        let (connected, _stream) = connect_task_manager_socket(&layout.candidates(), budget)
            .await
            .expect("connect");
        assert_eq!(
            connected, layout.legacy,
            "an older daemon's transition path"
        );

        // run/ listens and is never accepted on.
        let _unaccepted =
            std::os::unix::net::UnixListener::bind(&layout.run).expect("bind run/ unaccepted");
        let started = std::time::Instant::now();
        let (connected, _stream) = connect_task_manager_socket(&layout.candidates(), budget)
            .await
            .expect("connect");
        let took = started.elapsed();
        assert_eq!(
            connected, layout.legacy,
            "an unaccepted run/ socket is skipped"
        );
        assert!(
            took < budget + std::time::Duration::from_secs(1),
            "within the probe budget: took {took:?}"
        );
        drop(_unaccepted);
        std::fs::remove_file(&layout.run).expect("unlink run/");

        // run/ served.
        serve(&layout.run);
        let (connected, _stream) = connect_task_manager_socket(&layout.candidates(), budget)
            .await
            .expect("connect");
        assert_eq!(connected, layout.run, "run/ first when it is served");
    }

    /// A task-manager socket another account created where this user's
    /// clients look (a swapped socket) gets nothing from them: the probe
    /// sends it no `PassthroughPing` and does not count it as a daemon, and a
    /// connect refuses it (`PermissionDenied`) before the caller can send its
    /// registration. The other account is real: a child of this process that
    /// became `nobody`, which needs root; without root the helper must say
    /// so, and the peer-cred fake in `ah_ipc` (`same_user_connect_tests`) is
    /// the evidence.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn task_manager_clients_send_nothing_to_a_listener_of_another_account() {
        use ah_ipc::peer::other_user_peer::{NOBODY, listen};
        use std::os::unix::fs::PermissionsExt as _;
        let shared = tempfile::tempdir_in("/tmp").expect("tempdir");
        std::fs::set_permissions(shared.path(), std::fs::Permissions::from_mode(0o1777))
            .expect("chmod 1777");
        // SAFETY: geteuid(2) has no preconditions and cannot fail.
        if unsafe { libc::geteuid() } != 0 {
            let refused = listen(&shared.path().join("probe.sock"), NOBODY, b"")
                .map(drop)
                .expect_err("listening as another uid needs root");
            assert_eq!(
                refused.kind(),
                std::io::ErrorKind::PermissionDenied,
                "{refused}"
            );
            return;
        }
        // A daemon's answer, in case a client asks: a pong frame.
        let pong = TaskManagerMessage::PassthroughPong(0).to_length_prefixed_bytes();
        let budget = std::time::Duration::from_millis(500);

        let probed = shared.path().join("probed.sock");
        let mut squatter = listen(&probed, NOBODY, &pong).expect("listen as nobody");
        assert!(
            !task_manager_socket_answers(&probed, budget).await,
            "a listener of another account is no daemon of this user"
        );
        let received = squatter.read_until_closed().expect("squatter output");
        assert!(
            received.is_empty(),
            "the probe sent the other account {} bytes",
            received.len()
        );

        let connected = shared.path().join("connected.sock");
        let mut squatter = listen(&connected, NOBODY, &pong).expect("listen as nobody");
        let error =
            match connect_task_manager_socket(std::slice::from_ref(&connected), budget).await {
                Ok((path, _)) => panic!(
                    "connected to another account's listener at {}",
                    path.display()
                ),
                Err(error) => error,
            };
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::PermissionDenied,
            "{error}"
        );
        assert!(error.to_string().contains("uid 65534"), "{error}");
        assert!(
            squatter.read_until_closed().expect("squatter output").is_empty(),
            "nothing reaches the other account"
        );
    }

    /// The socket directory of an endpoint is this user's own: a missing one
    /// is created `0700`, and one of this user's with a looser mode is
    /// tightened to `0700`. The control of the two refusals below.
    #[cfg(unix)]
    #[test]
    fn an_owner_only_socket_directory_is_created_or_tightened() {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
        let scratch = tempfile::tempdir().expect("tempdir");
        let created = scratch.path().join("new").join("sockets");
        ensure_owner_only_socket_dir(&created).expect("create");
        let metadata = std::fs::symlink_metadata(&created).expect("lstat");
        assert!(metadata.is_dir());
        assert_eq!(metadata.permissions().mode() & 0o7777, 0o700);
        // SAFETY: geteuid(2) has no preconditions and cannot fail.
        assert_eq!(metadata.uid(), unsafe { libc::geteuid() });

        let loose = scratch.path().join("loose");
        std::fs::create_dir(&loose).expect("mkdir");
        std::fs::set_permissions(&loose, std::fs::Permissions::from_mode(0o755)).expect("755");
        ensure_owner_only_socket_dir(&loose).expect("tighten");
        assert_eq!(
            std::fs::symlink_metadata(&loose).expect("lstat").permissions().mode() & 0o7777,
            0o700
        );
    }

    /// A socket directory that is a symbolic link is refused, even to a
    /// directory of this user, and nothing is changed through it: the link
    /// could as well point at another account's directory.
    #[cfg(unix)]
    #[test]
    fn a_symlinked_socket_directory_is_refused() {
        use std::os::unix::fs::PermissionsExt as _;
        let scratch = tempfile::tempdir().expect("tempdir");
        let real = scratch.path().join("real");
        std::fs::create_dir(&real).expect("mkdir");
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o755)).expect("755");
        let link = scratch.path().join("link");
        std::os::unix::fs::symlink(&real, &link).expect("symlink");
        let error = ensure_owner_only_socket_dir(&link).expect_err("a symlinked directory");
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::PermissionDenied,
            "{error}"
        );
        assert!(error.to_string().contains("symbolic link"), "{error}");
        assert_eq!(
            std::fs::symlink_metadata(&real).expect("lstat").permissions().mode() & 0o7777,
            0o755,
            "nothing was changed through the link"
        );
    }

    /// A socket directory of this user whose mode cannot be made `0700` is
    /// refused: a failed `chmod` is an error, never ignored. This process's
    /// own `/proc/<pid>` is a real directory it owns whose mode the kernel
    /// refuses to change (`EPERM`), for root too.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_socket_directory_that_cannot_be_made_owner_only_is_refused() {
        let own = std::path::PathBuf::from(format!("/proc/{}", std::process::id()));
        let error = ensure_owner_only_socket_dir(&own).expect_err("a mode chmod cannot change");
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::PermissionDenied,
            "{error}"
        );
        assert!(
            error.to_string().contains("cannot be made owner-only"),
            "{error}"
        );
    }

    /// A socket directory another account owns is refused, and left as it
    /// is. As root a scratch directory is given to `nobody`; otherwise `/`,
    /// which root owns, is the other account's directory (no change is made
    /// before the owner check refuses it).
    #[cfg(unix)]
    #[test]
    fn a_socket_directory_another_account_owns_is_refused() {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
        let scratch = tempfile::tempdir().expect("tempdir");
        // SAFETY: geteuid(2) has no preconditions and cannot fail.
        let foreign = if unsafe { libc::geteuid() } == 0 {
            let foreign = scratch.path().join("foreign");
            std::fs::create_dir(&foreign).expect("mkdir");
            std::fs::set_permissions(&foreign, std::fs::Permissions::from_mode(0o755))
                .expect("755");
            std::os::unix::fs::chown(&foreign, Some(65534), Some(65534)).expect("chown nobody");
            foreign
        } else {
            std::path::PathBuf::from("/")
        };
        let before = std::fs::symlink_metadata(&foreign).expect("lstat");
        let error = ensure_owner_only_socket_dir(&foreign).expect_err("another account's");
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::PermissionDenied,
            "{error}"
        );
        assert!(error.to_string().contains("owned by uid"), "{error}");
        let after = std::fs::symlink_metadata(&foreign).expect("lstat");
        assert_eq!(
            (after.uid(), after.permissions().mode()),
            (before.uid(), before.permissions().mode()),
            "the other account's directory is left as it is"
        );
    }

    /// A dev-mode worktree's task-manager socket is its own, in
    /// `ah-dev/<checkout>/` beside the per-user `ah/`
    /// (`specs/Local-State-Channels.md` § State roots). At the per-user path a
    /// dev-shell daemon unlinked the socket the user's daemon served and took
    /// every recorder started afterwards, so their sessions never reached the
    /// fleet hub (arch, 2026-11-16). `AH_HOME` and `AH_SOCKET_DIR` still win.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn task_manager_socket_path_is_per_worktree_in_dev_mode() {
        let _guard = ENV_LOCK.lock().expect("env lock");
        let names = [
            "AH_DEV_MODE",
            "AH_HOME",
            "AH_SOCKET_DIR",
            "XDG_RUNTIME_DIR",
            "TMPDIR",
        ];
        let saved: Vec<_> = names.iter().map(|name| (*name, std::env::var_os(name))).collect();
        // A private runtime base, so the test creates nothing in the user's.
        let runtime = tempfile::tempdir_in("/tmp").expect("tempdir");
        let ah_home = tempfile::tempdir_in("/tmp").expect("tempdir");
        let socket_dir = tempfile::tempdir_in("/tmp").expect("tempdir");
        for name in ["AH_HOME", "AH_SOCKET_DIR"] {
            std::env::remove_var(name);
        }
        std::env::set_var("XDG_RUNTIME_DIR", runtime.path());
        std::env::set_var("TMPDIR", runtime.path());

        std::env::remove_var("AH_DEV_MODE");
        let per_user = task_manager_socket_path();
        std::env::set_var("AH_DEV_MODE", "1");
        // Read while AH_DEV_MODE is set: without it there is no suffix.
        let checkout = ah_domain_types::workspace::get_worktree_suffix();
        let dev = task_manager_socket_path();
        std::env::set_var("AH_HOME", ah_home.path());
        let dev_with_home = task_manager_socket_path();
        std::env::set_var("AH_SOCKET_DIR", socket_dir.path());
        let dev_with_socket_dir = task_manager_socket_path();

        for (name, value) in saved {
            match value {
                Some(value) => std::env::set_var(name, value),
                None => std::env::remove_var(name),
            }
        }

        // Expected through the same resolver: on macOS it spells a `/tmp`
        // base as `/private/tmp`.
        assert_eq!(
            per_user,
            portable_socket_path_in(&runtime.path().join("ah"), "task-manager.sock")
        );
        // The suffix needs a git checkout; a source tree without one (a
        // packaged build) has none, and the per-user path is then correct.
        let Some(checkout) = checkout else {
            assert_eq!(dev, per_user, "outside a checkout dev mode changes nothing");
            return;
        };
        assert_eq!(
            dev,
            portable_socket_path_in(
                &runtime.path().join("ah-dev").join(&checkout),
                "task-manager.sock"
            ),
            "a dev-mode worktree's socket is in ah-dev/<checkout>/"
        );
        assert_ne!(dev, per_user, "never the per-user daemon's socket");
        assert_eq!(
            dev_with_home,
            ah_home.path().join("run").join("task-manager").join("task-manager.sock"),
            "AH_HOME wins"
        );
        assert_eq!(
            dev_with_socket_dir,
            portable_socket_path_in(socket_dir.path(), "task-manager.sock"),
            "AH_SOCKET_DIR wins"
        );
    }

    /// The default task-manager pipe is the user's own: its name carries the
    /// user's SID, so another account's daemon never holds it and another
    /// account's pipe never has its name. A dev-mode worktree adds its suffix
    /// before the SID. Runs on every platform: the name is pure.
    #[test]
    fn default_task_manager_pipe_name_carries_the_user_sid() {
        const ALICE: &str = "S-1-5-21-1111111111-2222222222-3333333333-1001";
        const BOB: &str = "S-1-5-21-1111111111-2222222222-3333333333-1002";
        let alice = default_task_manager_pipe_name(ALICE, None).expect("alice");
        assert_eq!(
            alice,
            format!(r"\\.\pipe\agent-harbor-task-manager.{ALICE}")
        );
        assert_ne!(
            alice,
            default_task_manager_pipe_name(BOB, None).expect("bob"),
            "two accounts must never share the task-manager pipe"
        );
        assert_eq!(
            default_task_manager_pipe_name(ALICE, Some("checkout-0123abcd")).expect("dev"),
            format!(r"\\.\pipe\agent-harbor-task-manager-checkout-0123abcd.{ALICE}")
        );
        assert!(default_task_manager_pipe_name("Everyone", None).is_err());
    }

    /// Production keeps a well-known pipe name, because that is the name
    /// clients discover: this user's ([`default_task_manager_pipe_name`]).
    /// Only dev mode adds the worktree suffix.
    #[cfg(windows)]
    #[test]
    #[serial_test::serial(env)]
    fn task_manager_socket_path_uses_windows_default_pipe() {
        let _guard = ENV_LOCK.lock().expect("env lock");
        std::env::remove_var("AH_TASK_MANAGER_PIPE");
        std::env::remove_var("AH_DEV_MODE");
        let sid = ah_ipc::pipe_security::current_user_sid().expect("this user's SID");
        let path = task_manager_socket_path();
        assert_eq!(
            path.to_string_lossy(),
            format!(r"\\.\pipe\agent-harbor-task-manager.{sid}")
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
    #[serial_test::serial(env)]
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
            let sid = ah_ipc::pipe_security::current_user_sid().expect("this user's SID");
            let expected_suffix = ah_ipc::pipe_security::sanitize_pipe_component(&suffix);
            assert!(
                rendered.starts_with(r"\\.\pipe\agent-harbor-task-manager-")
                    && rendered.contains(&expected_suffix)
                    && rendered.ends_with(&format!(".{sid}")),
                "dev-mode pipe must be worktree-scoped so two checkouts cannot \
                 collide in the global pipe namespace, and the user's: {rendered}"
            );
            assert_ne!(
                rendered,
                format!(r"\\.\pipe\agent-harbor-task-manager.{sid}"),
                "dev-mode pipe must not reuse the production name"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    #[serial_test::serial(env)]
    fn task_manager_socket_path_honors_windows_override() {
        let _guard = ENV_LOCK.lock().expect("env lock");
        std::env::set_var("AH_TASK_MANAGER_PIPE", r"\\.\pipe\ah-custom-pipe");
        let path = task_manager_socket_path();
        std::env::remove_var("AH_TASK_MANAGER_PIPE");
        assert_eq!(path.to_string_lossy(), r"\\.\pipe\ah-custom-pipe");
    }
}

/// The awaiting-input event as the builds of commit d1cc792b encoded it: the
/// request, the timestamp and the kind, three fields. The current event has
/// two; its kind travels in its own union variant.
#[derive(SszDecode)]
struct LegacyAwaitingInputEvent {
    request: Vec<u8>,
    timestamp: u64,
    kind: ah_rest_api_contract::AwaitingInputKind,
}

/// The events of a legacy awaiting-input frame: the park, then its kind. `None`
/// when the bytes are not that frame, so the caller reports the original error.
fn legacy_awaiting_input(bytes: &[u8]) -> Option<Vec<SessionEvent>> {
    let awaiting_selector = SessionEvent::session_awaiting_input("", 0).as_ssz_bytes()[0];
    if bytes.first().copied() != Some(awaiting_selector) {
        return None;
    }
    let legacy = LegacyAwaitingInputEvent::from_ssz_bytes(&bytes[1..]).ok()?;
    let timestamp = legacy.timestamp;
    let kind = legacy.kind;
    let request = legacy.request;
    Some(vec![
        SessionEvent::SessionAwaitingInput(ah_rest_api_contract::SessionAwaitingInputEvent {
            request: request.clone(),
            timestamp,
        }),
        SessionEvent::SessionAwaitingInputKind(
            ah_rest_api_contract::SessionAwaitingInputKindEvent {
                request,
                timestamp,
                kind,
            },
        ),
    ])
}

/// The commit attribution as build 9825f3f6 (the first pin-12 candidate)
/// encoded it: the patch id inserted between the commit id and the parents.
/// Every other build carries the patch id in its own union variant, after the
/// commit event, so that the commit event keeps one layout across pins.
#[derive(SszDecode)]
struct LegacyCommitAttributedWithPatchIdEvent {
    session_id: Vec<u8>,
    repo_fingerprint: Vec<u8>,
    project_fingerprint: Vec<u8>,
    commit_sha: Vec<u8>,
    patch_id_sha256: Vec<u8>,
    parent_shas: Vec<Vec<u8>>,
    authored_at: Vec<u8>,
    lines_added: u64,
    lines_removed: u64,
    /// The `i64` as its two's-complement `u64` (`ssz_i64`).
    doc_lines_delta: u64,
    timestamp: u64,
}

/// The events of a 9825f3f6 commit attribution frame: the commit, then its
/// patch id when it had one. `None` when the bytes are not that frame, so the
/// caller reports the original error.
fn legacy_commit_with_patch_id(bytes: &[u8]) -> Option<Vec<SessionEvent>> {
    use ah_rest_api_contract::{SessionGitCommitAttributedEvent, SessionGitCommitPatchIdEvent};
    let commit_selector =
        SessionEvent::SessionGitCommitAttributed(SessionGitCommitAttributedEvent {
            session_id: Vec::new(),
            repo_fingerprint: Vec::new(),
            project_fingerprint: Vec::new(),
            commit_sha: Vec::new(),
            parent_shas: Vec::new(),
            authored_at: Vec::new(),
            lines_added: 0,
            lines_removed: 0,
            doc_lines_delta: 0,
            timestamp: 0,
        })
        .as_ssz_bytes()[0];
    if bytes.first().copied() != Some(commit_selector) {
        return None;
    }
    let legacy = LegacyCommitAttributedWithPatchIdEvent::from_ssz_bytes(&bytes[1..]).ok()?;
    let patch_id = (!legacy.patch_id_sha256.is_empty()).then(|| {
        SessionEvent::SessionGitCommitPatchId(SessionGitCommitPatchIdEvent {
            session_id: legacy.session_id.clone(),
            repo_fingerprint: legacy.repo_fingerprint.clone(),
            commit_sha: legacy.commit_sha.clone(),
            patch_id_sha256: legacy.patch_id_sha256,
            timestamp: legacy.timestamp,
        })
    });
    let commit = SessionEvent::SessionGitCommitAttributed(SessionGitCommitAttributedEvent {
        session_id: legacy.session_id,
        repo_fingerprint: legacy.repo_fingerprint,
        project_fingerprint: legacy.project_fingerprint,
        commit_sha: legacy.commit_sha,
        parent_shas: legacy.parent_shas,
        authored_at: legacy.authored_at,
        lines_added: legacy.lines_added,
        lines_removed: legacy.lines_removed,
        doc_lines_delta: legacy.doc_lines_delta as i64,
        timestamp: legacy.timestamp,
    });
    Some(std::iter::once(commit).chain(patch_id).collect())
}
