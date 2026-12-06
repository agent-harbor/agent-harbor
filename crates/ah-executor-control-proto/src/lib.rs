// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Executor-resident pull-RPC protocol carried over the enrollment QUIC channel
//! (Milestone M15).
//!
//! This crate defines the request/response envelopes that the server-side
//! REST handlers send into the executor (via the enrollment daemon's QUIC
//! connection) when they need data that lives on the executor side — diffs,
//! branch state, file contents, recorder logs, plus the executor-initiated
//! `Heartbeat` and `Goodbye` signals. The executor's account-limit reports
//! ([`account_limits`], Account Limits AL17) travel as control messages on
//! streams the executor opens, since these envelopes flow server → executor.
//!
//! ## Wire format
//!
//! Each RPC is a single QUIC bidi stream: the caller writes a 4-byte
//! little-endian length, then the JSON-encoded [`PullRpcRequest`]; the
//! responder writes a 4-byte length + JSON-encoded [`PullRpcResponse`] and
//! finishes the send side. Errors are encoded inside the response envelope
//! (so the stream itself never carries an exception); a closed stream with
//! no bytes signals a peer disconnect that the caller treats as
//! `executor_unreachable`.
//!
//! The format is intentionally simple — the streams are short-lived, the
//! payloads are small, and JSON makes the protocol observable in `tcpdump`.
//! When pull traffic grows we can swap to a binary codec without changing
//! the public surface in [`PullRpcRequest`] / [`PullRpcResponse`].
//!
//! ## Streaming
//!
//! [`PullRpcRequest::StreamSessionEvents`] is intentionally **deferred** to
//! a follow-up milestone (see plan-file Outstanding Tasks for M15). The
//! request variant is defined here so the executor-side dispatcher can
//! return a structured `not_implemented` error instead of an opaque
//! framing failure; the actual long-lived bidi-stream wiring lands later.

use std::{fmt, io, sync::Arc, time::Duration};

pub mod account_limits;
pub mod guest;
pub mod svid_renewal;
pub mod workspace;
pub use account_limits::{
    AccountLimitObservationsRefused, AccountLimitObservationsReported,
    ReportAccountLimitObservations,
};
pub use workspace::{
    MaterializePurpose, WorkspaceEntry, WorkspaceEntryKind, WorkspaceExpectation,
    WorkspaceInspection, WorkspaceOp, WorkspaceResult, WorkspaceScope,
};

use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Maximum size of a single pull-RPC message on the wire, in bytes. Large
/// enough for a generous unified-diff payload (8 MiB) but small enough to
/// guard against a malicious peer trying to allocate an unbounded buffer.
pub const MAX_MESSAGE_BYTES: usize = 8 * 1024 * 1024;

/// Idle timeout for the executor-control QUIC channel.
///
/// `ExecuteAgent` is currently a long-running unary RPC: the host sends one
/// request and may not receive the response until the agent exits. Cold VM
/// devshell builds can legitimately run for many minutes without sending QUIC
/// application frames, so the protocol needs a transport policy that does not
/// treat silent-but-active agent work as a dead peer.
pub const EXECUTOR_CONTROL_QUIC_IDLE_TIMEOUT: Duration = Duration::from_secs(6 * 60 * 60);

/// QUIC keepalive interval for executor-control connections.
///
/// Only one side technically needs keepalives, but both fleet and executor
/// endpoints install the same transport config so a future caller cannot
/// accidentally lower the negotiated timeout on one side of the channel.
pub const EXECUTOR_CONTROL_QUIC_KEEP_ALIVE_INTERVAL: Duration = Duration::from_secs(15);

/// Build the shared transport policy for executor-control QUIC connections.
pub fn executor_control_transport_config() -> Arc<quinn::TransportConfig> {
    let mut transport = quinn::TransportConfig::default();
    transport.max_idle_timeout(Some(
        EXECUTOR_CONTROL_QUIC_IDLE_TIMEOUT
            .try_into()
            .expect("executor-control QUIC idle timeout must fit quinn varint milliseconds"),
    ));
    transport.keep_alive_interval(Some(EXECUTOR_CONTROL_QUIC_KEEP_ALIVE_INTERVAL));
    Arc::new(transport)
}

/// A credential file that should be installed into the executor-side agent
/// HOME before an `ExecuteAgent` invocation starts.
///
/// `relative_path` is always interpreted relative to the target HOME and must
/// not be absolute or contain `..` components. The executor enforces that
/// invariant again before writing the file.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentCredentialFile {
    pub relative_path: String,
    pub contents_utf8: String,
}

impl fmt::Debug for AgentCredentialFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentCredentialFile")
            .field("relative_path", &self.relative_path)
            .field(
                "contents_utf8",
                &format_args!("<redacted:{} bytes>", self.contents_utf8.len()),
            )
            .finish()
    }
}

/// A credential-bearing environment variable to expose only to the
/// executor-side agent process.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentCredentialEnv {
    pub name: String,
    pub value: String,
}

impl fmt::Debug for AgentCredentialEnv {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentCredentialEnv")
            .field("name", &self.name)
            .field(
                "value",
                &format_args!("<redacted:{} bytes>", self.value.len()),
            )
            .finish()
    }
}

/// The label key under which a client hands the server a
/// [`SealedCredentialProjection`] when it creates a task
/// (`POST /api/v1/tasks`, `labels`). The server removes it from the stored
/// labels and carries it to the executor in the placed `ExecuteAgent`; it is
/// never echoed back to clients.
pub const CREDENTIAL_PROJECTION_LABEL: &str = "agentHarbor.credentialProjection";

/// A credential sealed by the launching device for ONE enrolled vault device,
/// the executor's (Self-Hosted-Fleet M7, `specs/Self-Hosted-Fleet.md` § 3.6
/// "Launcher projection").
///
/// Everything in it is ciphertext or non-secret routing: the server that
/// places the session, the relay and the durable command queue carry it
/// verbatim and can neither read nor forge it, and only the addressed device,
/// holding the vault's keys, opens it ([`ah_vault::Vault::open_projection`]).
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SealedCredentialProjection {
    /// The vault device the envelope is addressed to (the executor host's).
    pub device_id: String,
    /// The launch context the envelope is bound to: an opaque, non-secret
    /// per-launch identifier the sealing device chose.
    pub context: String,
    /// The sealed envelope, hex-encoded.
    pub envelope: String,
}

impl fmt::Debug for SealedCredentialProjection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SealedCredentialProjection")
            .field("device_id", &self.device_id)
            .field("context", &self.context)
            .field(
                "envelope",
                &format_args!("<sealed:{} bytes>", self.envelope.len()),
            )
            .finish()
    }
}

/// The prefix of every `ExecuteAgent` `credential_reference`:
/// the version of the reference format, followed by the base64url (no
/// padding) encoding of 32 random bytes. The server stores only a hash of it.
pub const CREDENTIAL_REFERENCE_PREFIX: &str = "ahcr1.";

/// The error code of an `ExecuteAgent` whose credential reference could not be
/// redeemed: refused by the gateway (unknown, already redeemed, bound to
/// another executor or command, expired, or its command no longer in flight)
/// or unreachable. The run never starts without its credentials, and the
/// gateway treats the code as terminal: a redelivery could only present the
/// same, now spent, reference.
pub const CREDENTIALS_REFUSED_CODE: &str = "credentials_refused";

/// The error code of an `ExecuteAgent`, or a hosted workspace operation, whose
/// configured session identity (`agent-session-user`) the executor refuses:
/// the daemon's own account, or one that can read what only the daemon may
/// (its identity key, its enrollment registry, its control socket;
/// `specs/Executor-Enrollment.md` §2.3.3). Deterministic, so the gateway treats
/// it as terminal: a redelivery is refused the same way.
pub const SESSION_IDENTITY_REFUSED_CODE: &str = "session_identity_refused";

/// The credentials a redeemed `ExecuteAgent` `credential_reference` delivers:
/// exactly the `credential_env` and `credential_files` the server built the
/// run with. Their `Debug` renderings redact every value.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct CredentialBundle {
    #[serde(default)]
    pub credential_env: Vec<AgentCredentialEnv>,
    #[serde(default)]
    pub credential_files: Vec<AgentCredentialFile>,
}

impl CredentialBundle {
    /// Whether the bundle carries no credential at all.
    pub fn is_empty(&self) -> bool {
        self.credential_env.is_empty() && self.credential_files.is_empty()
    }
}

// =============================================================================
// Request envelope
// =============================================================================

/// The [`PullRpcRequest::ExecuteAgent`] `agent` that runs the Agent Harbor
/// manager harness (`packages/workspace-manager-harness`) on the executor.
///
/// A hosted deployment places `taskExecutor.engine: "manager-harness"` work on
/// an organization's executor under this agent name; the executor launches the
/// harness against the hosted API with the task-scoped SDK credentials the
/// command carries (`AH_SDK_TOKEN`, `AH_SDK_BASE_URL`, `AH_TASK_ID`,
/// `AH_PARENT_SESSION_ID`).
pub const MANAGER_HARNESS_AGENT: &str = "manager-harness";

/// One RPC the server may issue against the executor. The variant name is
/// the method name from `Executor-Enrollment.plan.org §M15.Deliverables`;
/// the fields carry just the inputs (output shapes live on
/// [`PullRpcResponse`]).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "method", rename_all = "snake_case")]
pub enum PullRpcRequest {
    /// `GetSessionDiff(session_id)` → unified diff of the session's
    /// workspace against its base snapshot.
    GetSessionDiff { session_id: String },

    /// `GetSessionDiffPath(session_id, path)` → diff for a single path.
    GetSessionDiffPath { session_id: String, path: String },

    /// `ReadSessionFile(session_id, path)` → current session workspace file content.
    ReadSessionFile { session_id: String, path: String },

    /// `ListBranches(workspace_path?)` → list of branches the executor's
    /// AgentHarborFS knows about, optionally scoped by workspace.
    ListBranches {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace_path: Option<String>,
    },

    /// `BranchStatus(branch_id)` → current head + dirty marker for one branch.
    BranchStatus { branch_id: String },

    /// `BranchDiff(branch_id, against?)` → diff for one branch.
    BranchDiff {
        branch_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        against: Option<String>,
    },

    /// `ReadBranchFile(branch_id, path)` → file content.
    ReadBranchFile { branch_id: String, path: String },

    /// `WriteBranchFile(branch_id, path, bytes_b64)` → write file content.
    /// The bytes are base64-encoded so the payload is plain JSON; binary
    /// callers should treat the field as opaque.
    WriteBranchFile {
        branch_id: String,
        path: String,
        /// Base64-STANDARD-encoded file content.
        bytes_b64: String,
    },

    /// `GetSessionLogs(session_id, since?, until?, limit?)` → tailed
    /// recorder log slice.
    GetSessionLogs {
        session_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        since: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        until: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<u32>,
    },

    /// Session-Sharing M15: `GetRecordingMoments(session_id)` → the terminal
    /// snapshot-moment index for a session whose `recording.ahr` is held on
    /// the executor. Delegated by the front-door REST handler when it does not
    /// hold the authoritative (still-live) recording locally. The response
    /// body is the executor-rendered `RecordingMomentIndexResponse`, serialized
    /// as JSON so this protocol crate need not depend on the REST contract.
    GetRecordingMoments { session_id: String },

    /// Session-Sharing M15: `RecordingSeek(session_id, request)` → the terminal
    /// state (rendered grid) and/or minimal AHR event range at a given moment.
    /// `request_json` carries the serialized `RecordingSeekRequest`.
    RecordingSeek {
        session_id: String,
        /// Serialized `RecordingSeekRequest` (JSON) so the proto crate stays
        /// free of the REST-contract dependency.
        request_json: String,
    },

    /// Session-Sharing M15: `GetRecordingHistory(session_id, query)` → a bounded
    /// AHR event range. `query_json` carries the serialized
    /// `RecordingHistoryQuery`.
    GetRecordingHistory {
        session_id: String,
        /// Serialized `RecordingHistoryQuery` (JSON).
        query_json: String,
    },

    /// `StreamSessionEvents(session_id)` — long-lived bidi stream. The
    /// dispatcher returns a `not_implemented` error in M15; the full
    /// streaming path is deferred to a follow-up.
    StreamSessionEvents { session_id: String },

    /// `Heartbeat()` — executor-initiated liveness signal. Carries the
    /// executor_id so the server side can drive
    /// `ExecutorPresenceRegistry::record_heartbeat`.
    Heartbeat { executor_id: String },

    /// `Goodbye(reason)` — graceful-shutdown signal from the executor.
    /// The server transitions the executor to `Lost` immediately on
    /// receipt; `reattach_window` semantics still apply.
    Goodbye { executor_id: String, reason: String },

    /// LR3: `ExecuteAgent(...)` — host-initiated request to run an
    /// agent invocation inside the executor's VM. Used by the LR3
    /// `vm-sessions/launch` flow after enrollment lands. For LR3 this
    /// is a long-running unary RPC: the in-VM dispatcher spawns the
    /// agent process, waits for it to exit, captures stdout/stderr,
    /// and returns the exit status. Streaming output is deferred to a
    /// follow-up (the host caller is the REST handler, which forwards
    /// the captured output back to the CLI in the synchronous launch
    /// response).
    ExecuteAgent {
        /// Host-assigned session identifier. Newer callers provide this so
        /// executor-side AHR upload, pull-RPC diff routing, and host session
        /// metadata all refer to the same launch. Older callers may omit it;
        /// executors keep their legacy `vm-session-<executor>` fallback.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        /// Stable identifier for the agent kind — matches
        /// `ah_domain_types::AgentSoftware::to_string()` (e.g. `claude`,
        /// `codex`).
        agent: String,
        /// Optional natural-language prompt forwarded as `--prompt`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prompt: Option<String>,
        /// Working directory inside the VM. When `None` the in-VM
        /// dispatcher uses its default workspace.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
        /// Optional model override. Forwarded as `--model`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        /// Optional ACP stdio command to run through `ah tui acp-client`.
        ///
        /// Only meaningful when `agent == "acp"`. This is kept as the
        /// original command string so callers can preserve shell quoting for
        /// ACP agent args.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        acp_agent_cmd: Option<String>,
        /// When true, the in-VM agent runs without a TTY (matches the
        /// `ah agent start --non-interactive` semantics).
        #[serde(default)]
        non_interactive: bool,
        /// Snapshot provider override (`auto` | `none` | …) — matches
        /// the CLI's `--fs-snapshots` flag string form.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fs_snapshots: Option<String>,
        /// Scoped credential files to install into the executor-side
        /// agent HOME. Used instead of broad host-HOME mounts for remote
        /// VM/devcontainer sessions.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        credential_files: Vec<AgentCredentialFile>,
        /// Scoped credential env vars to expose to the agent process.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        credential_env: Vec<AgentCredentialEnv>,
        /// The opaque, single-use reference a durable command carries in
        /// place of `credential_env` and `credential_files`
        /// ([`CREDENTIAL_REFERENCE_PREFIX`]).
        ///
        /// A command written to the durable queue never holds a credential
        /// value: the server seals the credentials in a grant bound to the
        /// command and the target executor, and the command carries only this
        /// reference. When the executor starts the run it redeems the
        /// reference over its own SVID-authenticated connection for the
        /// [`CredentialBundle`] (the gateway checks the binding and burns the
        /// grant), then runs the agent with those values
        /// (`specs/Durable-Execution-State-and-HA.md` §4, "No long-lived
        /// secrets in durable payloads"). Older executors ignore the field
        /// and run without the credentials, which a credentialed agent such
        /// as the manager harness refuses.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        credential_reference: Option<String>,
        /// A credential sealed by the launching device for this executor's vault
        /// device ([`SealedCredentialProjection`]). Unlike `credential_env` it
        /// carries no credential value, so the server can relay it, durably,
        /// without holding the credential; the executor opens it with its own
        /// device key before the agent runs and the run never starts without it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        credential_projection: Option<Box<SealedCredentialProjection>>,
        /// Relative files to collect from the executor-side cwd after the
        /// agent exits. Used for coordinator-readable artifacts such as
        /// review reports produced in an isolated VM/devcontainer workspace.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        output_files: Vec<String>,
        /// The session's assembled prompt (Enabled-Practices EP2,
        /// `specs/Enabled-Practices.md` § "Prompt assembly"): the JSON
        /// `ah_prompt_assembly::PromptSnapshot` document the server assembled
        /// and recorded for the session, which the executor delivers to the
        /// agent unchanged — the system text on the agent's own system-prompt
        /// channel, or in front of the first user turn when the agent has none,
        /// and the task fragments in front of the first user turn — exactly as
        /// a local launcher's `--prompt-snapshot` delivers it. It is
        /// instruction text, never a credential.
        ///
        /// An executor built before this field would ignore it and run the
        /// agent without its instructions, so the server places a session
        /// that carries one only on an executor that advertises
        /// [`PROMPT_SNAPSHOT_FEATURE`]; an executor that receives one refuses
        /// the run rather than drop it when the snapshot does not verify
        /// ([`PROMPT_SNAPSHOT_REFUSED_CODE`]).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prompt_snapshot: Option<String>,
        /// The session's hard deadline, in Unix seconds (D5,
        /// `specs/Executor-Enrollment.md` §3.1.1, Batch K2c-2): when the
        /// server placed the session plus its maximum session lifetime
        /// (`max_session_lifetime_secs`). A guest-mode host never lets the
        /// session's guest outlive it, and the server's reaper ends the
        /// session once it passes, whether or not the session has a
        /// `session_instance` lease. `None` from a server that predates it, or
        /// for a launch with no session deadline; a guest-mode host then falls
        /// back to its own `max-session-lifetime-secs` from the launch. An
        /// executor that predates it ignores it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_deadline_unix: Option<i64>,
    },

    /// Reattach (`Executor-Enrollment.md` §6.7.1): ask the executor for the
    /// **buffered** terminal result of an [`PullRpcRequest::ExecuteAgent`]
    /// dispatch whose response could not be delivered because the QUIC
    /// connection it was issued on died mid-run.
    ///
    /// §6.7.1 requires that when a `Lost` executor reattaches inside its
    /// `reattach_window` "the server re-emits any RPC-in-flight responses it
    /// buffered". This is the wire verb that makes that possible for
    /// `ExecuteAgent`, whose exit code, stdout, stderr and
    /// `--collect-output-file` payloads all live in one terminal frame.
    ///
    /// ## Why this is NOT a re-send of `ExecuteAgent`
    ///
    /// At-most-once execution is a **structural** property here, not a
    /// convention: the server never sends `ExecuteAgent` twice for one launch.
    /// Re-sending it would ask the guest to run the agent again, and an
    /// executor predating reattach support would happily do so — a second,
    /// unwanted agent run with real side effects. `AwaitAgentResult` can only
    /// ever return the result of a run that has **already** started:
    ///
    /// - run still in flight → the responder joins it and answers when it ends;
    /// - run finished → the buffered [`AgentExitPayload`] is returned verbatim;
    /// - nothing retained under that `session_id` → a structured
    ///   [`AGENT_RESULT_NOT_RETAINED_CODE`] error.
    ///
    /// An executor that predates this variant fails to decode it and drops the
    /// stream, which surfaces on the caller as a codec error — a clear failure,
    /// never a second agent run and never a hang.
    AwaitAgentResult {
        /// The `ExecuteAgent.session_id` of the dispatch whose terminal result
        /// is wanted. Host-assigned and unique per launch, so it identifies
        /// exactly one run on exactly one executor.
        session_id: String,
    },

    /// A hosted workspace operation ([`workspace`]): read or write the task's
    /// `.ah/` state, inspect, snapshot, seek or fork the workspace of
    /// `session_id`, which lives at `root` on this executor. The server sends
    /// it instead of touching its own disk
    /// (`specs/Hosted-Tenant-Isolation.md` §"The server's own filesystem").
    Workspace {
        /// The session the operation acts for: the placement the server routed
        /// it by (`hosted_executor_assignments.executor_session_id`).
        session_id: String,
        /// The workspace's absolute path on this executor, from the server's
        /// durable record of the task or session.
        root: String,
        op: WorkspaceOp,
    },

    /// Graph-Workflows (hosted operation executions): run a durable task
    /// operation's pinned program — a `script` operation's inline script or a
    /// `workflow` operation's registered command — as the operation's
    /// execution session (`specs/Graph-Workflows.md`, "Operation executions on
    /// an organization's executor").
    ///
    /// Only an executor that advertises [`OPERATION_PROGRAM_FEATURE`] is sent
    /// one. Like [`PullRpcRequest::ExecuteAgent`] it is non-idempotent: the
    /// executor journals it before the program starts, so a redelivery after a
    /// crash answers [`PullRpcResponse::OutcomeUnknown`] and never runs the
    /// program twice. It carries no credential.
    ExecuteOperation(OperationExecutionRequest),

    /// Stop the program of the execution session `session_id` (its
    /// [`OperationExitPayload::outcome`] is then
    /// [`OperationOutcome::Cancelled`]) and remember the cancellation, so an
    /// [`PullRpcRequest::ExecuteOperation`] for that session that arrives
    /// later runs nothing. Idempotent; answered [`PullRpcResponse::Ack`].
    CancelOperation { session_id: String },

    /// Resume a session on this executor in an agent's own resume, under
    /// `ah agent record` ([`ResumeAgentRequest`]): Fleet-Session-Archive.md
    /// §5. Its [`ResumeSource`] says what is resumed: an archived recording
    /// ([`ResumeSource::Archived`], FSA7) or a native session in this
    /// executor's store, in place ([`ResumeSource::Native`], FSA7b).
    ///
    /// Like [`PullRpcRequest::ExecuteAgent`] it launches an agent, so it is
    /// non-idempotent: the executor journals it before anything runs, and a
    /// redelivery answers the first delivery's result (or
    /// [`PullRpcResponse::OutcomeUnknown`]) without running the agent again.
    /// Answered [`PullRpcResponse::AgentResumed`], or an error whose code is
    /// one of the `RESUME_*` codes, [`SESSION_IDENTITY_REFUSED_CODE`] or
    /// [`workspace::PATH_REFUSED_CODE`].
    ResumeAgent(ResumeAgentRequest),

    /// The session `session_id` has ended on the server: its row was deleted
    /// (which deletes its placement, the route of every post-run surface to
    /// this executor), or the reaper ended it past its deadline
    /// (`specs/Executor-Enrollment.md` §3.1.1, owner decision D8; §6.3). Its
    /// agent run ending does not end it: the session's diff, file reads,
    /// review, recording and forks are still served from this executor after
    /// its run completed, failed or was cancelled.
    ///
    /// The executor releases what it holds for the session. A guest-mode host
    /// tears the session's guest down (its VM, its disk, its key). A host-mode
    /// executor releases only the session's in-memory state (its retained
    /// result) and never deletes a workspace, a snapshot or a recording.
    ///
    /// Idempotent, answered [`PullRpcResponse::Ack`]: a session the executor
    /// holds nothing for is no error. The server enqueues exactly one per
    /// session end, durably, under a command id derived from the session, and
    /// delivers it only to an executor that advertises [`SESSION_END_FEATURE`].
    EndSession { session_id: String },
}

/// The feature an executor advertises when it understands
/// [`PullRpcRequest::EndSession`] (§6.8). The gateway delivers an
/// `EndSession` only to an executor that advertises it; for one built before
/// it, the command is completed without delivery.
pub const SESSION_END_FEATURE: &str = "sessions.end";

/// [`SESSION_END_FEATURE`]'s version.
pub const SESSION_END_FEATURE_VERSION: &str = "1.0.0";

// =============================================================================
// Resuming a session on an executor (Fleet-Session-Archive FSA7, FSA7b)
// =============================================================================

/// The [`PullRpcRequest::ResumeAgent`] payload.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ResumeAgentRequest {
    /// The continuation: the session the hub placed on this executor for the
    /// resumed run. Its recording uploads under this id, with the executor's
    /// recording-upload credential for it.
    pub session_id: String,
    /// The agent to resume in (`claude-code` or `codex`).
    pub agent: String,
    /// What is resumed.
    pub source: ResumeSource,
    /// The turn the resumed agent takes. The run is one non-interactive turn:
    /// no terminal is attached to an executor's agent.
    pub prompt: String,
    /// The working directory, when the caller named one; otherwise the one
    /// the source names. Checked like an `ExecuteAgent` `cwd` (the roots this
    /// executor serves). A [`ResumeSource::Native`] resume runs in the
    /// session's own recorded directory, so it names none (`bad_request`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// The source session's assembled prompt (Enabled-Practices EP2,
    /// `specs/Enabled-Practices.md` § "Prompt assembly"): the JSON
    /// `ah_prompt_assembly::PromptSnapshot` document the hub recorded for the
    /// continuation, a copy of the one its source ran with. The resumed
    /// transcript already carries the source's first user turn, and with it
    /// any instructions that rode that turn; the system text of an agent that
    /// took it on its own system-prompt channel (Claude Code's
    /// `--append-system-prompt` / `--system-prompt`) is not part of the
    /// transcript, so the executor applies it again on that channel. Only an
    /// [`ResumeSource::Archived`] resume carries one: a native session the hub
    /// never recorded has no snapshot. Like `ExecuteAgent`'s it is
    /// instruction text, never a credential; the hub sends one only to an
    /// executor that advertises [`PROMPT_SNAPSHOT_FEATURE`], and an executor
    /// that cannot deliver it refuses the run
    /// ([`PROMPT_SNAPSHOT_REFUSED_CODE`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_snapshot: Option<String>,
    /// Scoped credential env vars the resumed agent is given, as an
    /// `ExecuteAgent`'s `credential_env` (FM23 step 5, approved 2026-11-29 by
    /// operator, relayed by fm-mgr): the hub sends a resumed Manager session
    /// its `AH_JWT` and `AH_API_BASE_URL` here. A durable command never carries
    /// them: the hub seals them in a grant bound to the command and the
    /// executor, and the request carries only `credential_reference`, which
    /// the executor redeems before the agent runs.
    ///
    /// Versioned with [`SESSION_RESUME_FEATURE`]: an executor redeems them
    /// from version 1.1.0 on ([`SESSION_RESUME_CREDENTIALS_VERSION_REQ`]), and
    /// the hub sends them only to an executor that advertises it. Both fields
    /// are optional on the wire and absent when empty, so a request without
    /// them is exactly what an executor built before them decodes, and a
    /// request from a hub built before them decodes here with none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub credential_env: Vec<AgentCredentialEnv>,
    /// The opaque, single-use reference a durable command carries in place
    /// of `credential_env` ([`CREDENTIAL_REFERENCE_PREFIX`]), redeemed over
    /// the executor's own SVID-authenticated connection for the
    /// [`CredentialBundle`] the hub sealed, exactly as an `ExecuteAgent`'s.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_reference: Option<String>,
}

/// What a [`ResumeAgentRequest`] resumes.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ResumeSource {
    /// The archived recording (`events.ahr`) of the hub's session
    /// `session_id`, which the continuation continues (`continues_from`). The
    /// executor downloads it with its credential for the continuation,
    /// which the hub admits for that one source only, writes a native session
    /// from it through the agent's `AgentSessionWriter`, and resumes that
    /// (`ah session resume-ahr`'s steps).
    Archived { session_id: String },
    /// The agent-native session `native_session_id` (a Claude Code session
    /// id, a Codex thread id) already in this executor's own store for the
    /// request's agent, resumed in place (FSA7b): the agent's own resume runs
    /// in the session's recorded working directory, the transcript grows where
    /// it is, and nothing is downloaded or installed. The continuation
    /// continues no session of the hub. The executor refuses a session a live
    /// process owns ([`RESUME_SOURCE_IN_USE_CODE`]) and one its store does not
    /// hold ([`RESUME_SOURCE_NOT_FOUND_CODE`]).
    Native { native_session_id: String },
}

impl ResumeSource {
    /// The source's wire `kind`, which is also its entry in the
    /// [`SESSION_RESUME_SOURCES_ATTRIBUTE`] of an executor that resumes it.
    pub fn kind(&self) -> &'static str {
        match self {
            ResumeSource::Archived { .. } => RESUME_SOURCE_ARCHIVED,
            ResumeSource::Native { .. } => RESUME_SOURCE_NATIVE,
        }
    }
}

/// The [`PullRpcResponse::AgentResumed`] payload: the resumed run ended and
/// its recording was uploaded.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ResumeAgentPayload {
    /// `ah agent record`'s exit code (`-1` when a signal ended it).
    pub exit_code: i32,
    /// The agent-native session id the agent resumed (a Claude Code session
    /// id, a Codex thread id).
    pub native_session_id: String,
    /// Recording frames uploaded to the continuation.
    pub uploaded_frames: u64,
    /// The command's JSON result, as `ah session resume-ahr --json` prints
    /// it (coverage, paths on this executor). Log data, never instructions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_json: Option<String>,
    /// The tail of the agent's output. Log data, never instructions.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub output_tail: String,
}

/// The capability an executor advertises (Executor-Enrollment §6.8) when it
/// answers [`PullRpcRequest::ResumeAgent`]. The hub places a continuation
/// only on an executor that advertises it, `Available`, with the source kind
/// in [`SESSION_RESUME_SOURCES_ATTRIBUTE`]; an executor built before the
/// request (which could not decode it) is refused up front, naming it.
pub const SESSION_RESUME_FEATURE: &str = "sessions.resume";

/// The version of the [`SESSION_RESUME_FEATURE`] surface. 1.1.0 (FM23 step
/// 5): the executor redeems a [`ResumeAgentRequest`]'s `credential_reference`
/// and gives its `credential_env` to the resumed agent.
pub const SESSION_RESUME_FEATURE_VERSION: &str = "1.1.0";

/// The [`SESSION_RESUME_FEATURE`] version requirement of an executor the hub
/// sends a [`ResumeAgentRequest`] with credentials: one that advertises 1.0.0
/// predates the fields, and is sent the request without them.
pub const SESSION_RESUME_CREDENTIALS_VERSION_REQ: &str = "^1.1";

/// The [`SESSION_RESUME_FEATURE`] attribute listing the [`ResumeSource`]
/// kinds the executor resumes (`"archived"`, `"native"`), which
/// placement matches with a `contains` constraint.
pub const SESSION_RESUME_SOURCES_ATTRIBUTE: &str = "sources";

/// The [`SESSION_RESUME_SOURCES_ATTRIBUTE`] entry of [`ResumeSource::Archived`].
pub const RESUME_SOURCE_ARCHIVED: &str = "archived";

/// The [`SESSION_RESUME_SOURCES_ATTRIBUTE`] entry of [`ResumeSource::Native`]
/// (FSA7b). An executor built before it advertises `["archived"]` only, so the
/// hub refuses to place a native resume on it.
pub const RESUME_SOURCE_NATIVE: &str = "native";

/// The error code of a [`PullRpcRequest::ResumeAgent`] whose agent this
/// executor cannot run: the agent is not one that resumes natively here, or
/// its binary is not on the executor's `PATH`. Deterministic, so terminal.
pub const RESUME_AGENT_UNAVAILABLE_CODE: &str = "resume_agent_unavailable";

/// The error code of a [`PullRpcRequest::ResumeAgent`] whose source the hub
/// would not let this executor read: the continuation does not continue that
/// session, or is no longer placed here. Nothing was installed or launched.
pub const RESUME_SOURCE_REFUSED_CODE: &str = "resume_source_refused";

/// The error code of a [`PullRpcRequest::ResumeAgent`] that this executor
/// does not perform in its configuration (its agent sessions run as another
/// account than the daemon's, for which the archived resume is not built).
pub const RESUME_UNSUPPORTED_CODE: &str = "resume_unsupported";

/// The error code of a [`PullRpcRequest::ResumeAgent`] whose source holds
/// nothing this executor can resume (no conversation, no working directory,
/// a working directory that does not exist here).
pub const RESUME_SOURCE_UNUSABLE_CODE: &str = "resume_source_unusable";

/// The error code of a native [`PullRpcRequest::ResumeAgent`]
/// ([`ResumeSource::Native`]) whose session the agent's store on this executor
/// does not hold. The message names the session id, the agent, the executor
/// and the store. Nothing was launched.
pub const RESUME_SOURCE_NOT_FOUND_CODE: &str = "resume_source_not_found";

/// The error code of a native [`PullRpcRequest::ResumeAgent`] whose session a
/// live process owns (Fleet-Session-Archive.md §5, "Owned by a live process"):
/// the agent still runs it, or another resume of it runs on this executor.
/// The message names the evidence (the process, the lock, the recent write).
/// Nothing was launched. Terminal for the gateway: a redelivery is answered
/// from the journal, and the caller retries once the owner has ended.
pub const RESUME_SOURCE_IN_USE_CODE: &str = "resume_source_in_use";

// =============================================================================
// Assembled prompts (Enabled-Practices EP2)
// =============================================================================

/// The capability an executor advertises (Executor-Enrollment §6.8) when it
/// delivers an [`PullRpcRequest::ExecuteAgent`]'s `prompt_snapshot` to the
/// agent. The hub places a session whose prompt it assembles only on an
/// executor that advertises it, `Available`: an executor built before the
/// field would decode the request, ignore the snapshot and run the agent
/// without its instructions, so it is refused up front, naming the
/// capability, and nothing is placed.
pub const PROMPT_SNAPSHOT_FEATURE: &str = "sessions.prompt_snapshot";

/// The version of the [`PROMPT_SNAPSHOT_FEATURE`] surface.
pub const PROMPT_SNAPSHOT_FEATURE_VERSION: &str = "1.0.0";

/// The error code of an [`PullRpcRequest::ExecuteAgent`] whose
/// `prompt_snapshot` the executor cannot deliver: it does not parse, names a
/// format or delivery channel this executor does not know, or its system text
/// does not match its recorded hash. Nothing was launched. Deterministic, so
/// the gateway treats it as terminal: a redelivery carries the same snapshot.
pub const PROMPT_SNAPSHOT_REFUSED_CODE: &str = "prompt_snapshot_refused";

// =============================================================================
// Operation executions (Graph-Workflows: hosted operation executions)
// =============================================================================

/// The capability an executor advertises (Executor-Enrollment §6.8) when it
/// runs operation programs ([`PullRpcRequest::ExecuteOperation`]).
pub const OPERATION_PROGRAM_FEATURE: &str = "operations.program";

/// The version of the [`OPERATION_PROGRAM_FEATURE`] surface.
pub const OPERATION_PROGRAM_FEATURE_VERSION: &str = "1.0.0";

/// The [`OPERATION_PROGRAM_FEATURE`] attribute mapping each workflow command
/// the executor registers to its [`AdvertisedWorkflowCommand`].
pub const WORKFLOW_COMMANDS_ATTRIBUTE: &str = "workflowCommands";

/// The [`OPERATION_PROGRAM_FEATURE`] attribute listing one
/// [`workflow_pin`] per registered command, which placement matches with a
/// `contains` constraint so a `workflow` execution lands only on an executor
/// registering exactly the pinned program.
pub const WORKFLOW_PINS_ATTRIBUTE: &str = "workflowPins";

/// The [`OPERATION_PROGRAM_FEATURE`] attribute listing the script
/// interpreters (`node`, `python`, `bash`, `sh`) the executor can run a
/// script asset under, which placement matches with a `contains` constraint
/// so a `script` execution lands only on an executor that has its pinned
/// interpreter. An executor that predates it lists none and is placed no
/// script.
pub const INTERPRETERS_ATTRIBUTE: &str = "interpreters";

/// The [`WORKFLOW_PINS_ATTRIBUTE`] entry of command `name` pinned at `digest`.
pub fn workflow_pin(name: &str, digest: &str) -> String {
    format!("{name}@{digest}")
}

/// One workflow command as an executor advertises it under
/// [`WORKFLOW_COMMANDS_ATTRIBUTE`]: everything the server needs to pin and
/// validate an operation naming it, and nothing about where the program
/// lives on the executor.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AdvertisedWorkflowCommand {
    /// `sha256:<hex>` of the program file.
    pub digest: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interpreter: Option<String>,
    #[serde(default)]
    pub idempotent: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_schema: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// The program an [`OperationExecutionRequest`] runs.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum OperationProgram {
    /// A `script` operation's inline asset.
    Script {
        /// The asset's path as the operation names it (only its last segment,
        /// sanitized, becomes the file name on the executor).
        path: String,
        /// `node`, `python`, `bash` or `sh`.
        interpreter: String,
        /// The script's exact bytes.
        content: String,
        /// The `sha256:` digest the operation pinned; the executor refuses
        /// bytes that do not hash to it.
        digest: String,
    },
    /// A `workflow` operation's registered command.
    Workflow {
        /// The command's registered name on the executor.
        command: String,
        /// The program digest the operation pinned; the executor refuses to
        /// run a registration whose program no longer hashes to it.
        digest: String,
        /// The request's arguments, appended to the registration's own.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        args: Vec<String>,
    },
}

/// The sandbox an operation's program runs under: the `ah sandbox` type and
/// flags of the task's sessions.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OperationSandbox {
    pub sandbox_type: String,
    #[serde(default)]
    pub flags: Vec<String>,
}

/// The [`PullRpcRequest::ExecuteOperation`] payload.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OperationExecutionRequest {
    /// The execution session (host-assigned, unique per attempt).
    pub session_id: String,
    pub task_id: String,
    pub operation_id: String,
    pub operation_key: String,
    pub attempt: u32,
    pub program: OperationProgram,
    /// The operation's input, written to the file `AH_OPERATION_INPUT`
    /// names.
    #[serde(default)]
    pub input: serde_json::Value,
    /// The task workspace on this executor: the program's working directory.
    pub cwd: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_seconds: Option<u64>,
    /// `Some` when the task's sessions are sandboxed: the program then runs
    /// under `ah sandbox`, and not at all when that is impossible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox: Option<OperationSandbox>,
    /// Credential environment of the run: the SDK token a registered
    /// workflow command's execution is given, bound to its own operation
    /// (Graph-Workflows GW4). Minted by the server when it dispatches the
    /// command and, like an `ExecuteAgent`'s, never carried by the durable
    /// command: the dispatch seals it into a grant bound to the command and
    /// its executor, leaving only [`Self::credential_reference`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub credential_env: Vec<AgentCredentialEnv>,
    /// The single-use reference the executor redeems for
    /// [`Self::credential_env`] over its own connection when the run starts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_reference: Option<String>,
}

/// How an operation's program run ended, as the executor reports it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum OperationOutcome {
    /// The program exited 0; `result` is the JSON it wrote to
    /// `AH_OPERATION_OUTPUT`, absent when it wrote none.
    Exited {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        result: Option<serde_json::Value>,
    },
    /// The program exited non-zero or was killed.
    Failed {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
        detail: String,
    },
    /// The program outlived its timeout and was retired.
    TimedOut { after_seconds: u64 },
    /// The program exited 0 but its result file is not acceptable JSON.
    OutputInvalid { detail: String },
    /// What would have run does not match the operation's pin; nothing ran.
    AssetMismatch { detail: String },
    /// The program could not be started; nothing ran.
    NotStarted { detail: String },
    /// [`PullRpcRequest::CancelOperation`] stopped it (or kept it from
    /// starting).
    Cancelled,
}

/// The [`PullRpcResponse::OperationExited`] payload. The output tails are
/// LOG DATA: recorded on the session, never read as a result or a directive.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OperationExitPayload {
    pub outcome: OperationOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stdout_tail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stderr_tail: Option<String>,
}

/// **Canonical identity tuple carried on every executor RPC**
/// (Durable-Execution-State-and-HA M4 §4): `{cell_id, shard_id, shard_epoch,
/// operation_id}`. The executor **rejects any `shard_epoch` lower than the
/// highest it has accepted for that exact `(cell_id, shard_id)`** — so a
/// buffered command from an old shard owner cannot execute, while another
/// shard's independent epoch is unaffected. `org_id` is carried for scoping.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RpcFencing {
    pub cell_id: String,
    pub org_id: String,
    pub shard_id: String,
    pub shard_epoch: i64,
    pub operation_id: String,
}

/// A [`PullRpcRequest`] wrapped with its [`RpcFencing`] tuple
/// (Durable-Execution-State-and-HA M4 §4). The server-side caller stamps the
/// fencing of the shard that owns the target session; the executor checks it
/// against its durable per-`(cell_id, shard_id)` highest-accepted epoch before
/// running the request, rejecting a stale-owner RPC.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FencedPullRpcRequest {
    pub fencing: RpcFencing,
    pub request: PullRpcRequest,
}

/// The error code an executor returns when it rejects an RPC whose
/// `shard_epoch` is below the highest it has accepted for the `(cell_id,
/// shard_id)` key — a stale-owner RPC (Durable-Execution-State-and-HA M4 §4).
pub const STALE_EPOCH_CODE: &str = "stale_shard_epoch";

/// The error code an executor returns for an
/// [`PullRpcRequest::AwaitAgentResult`] it cannot answer: no run for that
/// `session_id` is retained any more (it was never started here, or its bounded
/// retention window expired). Distinct from `not_found` so a caller can tell
/// "this reattach came too late" from a generic lookup miss, and distinct from
/// any success shape so a lost result is never mistaken for an empty one.
pub const AGENT_RESULT_NOT_RETAINED_CODE: &str = "agent_result_not_retained";

impl PullRpcError {
    /// Build the stale-epoch rejection envelope.
    pub fn stale_epoch(detail: impl Into<String>) -> Self {
        Self {
            code: STALE_EPOCH_CODE.to_string(),
            message: detail.into(),
        }
    }
}

impl PullRpcRequest {
    /// The session a request acts for, when it names one: the session whose
    /// workspace, recording or run it reads or drives. A gateway delivers a
    /// session-scoped executor identity only requests that name its own
    /// session (`specs/Executor-Enrollment.md` §3.1.1), so a request that
    /// names none (a branch, the executor itself) is never one of them.
    pub fn session_id(&self) -> Option<&str> {
        match self {
            PullRpcRequest::GetSessionDiff { session_id }
            | PullRpcRequest::GetSessionDiffPath { session_id, .. }
            | PullRpcRequest::ReadSessionFile { session_id, .. }
            | PullRpcRequest::GetSessionLogs { session_id, .. }
            | PullRpcRequest::GetRecordingMoments { session_id }
            | PullRpcRequest::RecordingSeek { session_id, .. }
            | PullRpcRequest::GetRecordingHistory { session_id, .. }
            | PullRpcRequest::StreamSessionEvents { session_id }
            | PullRpcRequest::AwaitAgentResult { session_id, .. }
            | PullRpcRequest::Workspace { session_id, .. }
            | PullRpcRequest::CancelOperation { session_id }
            | PullRpcRequest::EndSession { session_id } => Some(session_id),
            PullRpcRequest::ExecuteAgent { session_id, .. } => session_id.as_deref(),
            PullRpcRequest::ExecuteOperation(request) => Some(&request.session_id),
            PullRpcRequest::ResumeAgent(request) => Some(&request.session_id),
            PullRpcRequest::ListBranches { .. }
            | PullRpcRequest::BranchStatus { .. }
            | PullRpcRequest::BranchDiff { .. }
            | PullRpcRequest::ReadBranchFile { .. }
            | PullRpcRequest::WriteBranchFile { .. }
            | PullRpcRequest::Heartbeat { .. }
            | PullRpcRequest::Goodbye { .. } => None,
        }
    }

    /// Stable string used for tracing/log lines. Mirrors the variant name
    /// in lowercase snake_case.
    pub fn method_name(&self) -> &'static str {
        match self {
            PullRpcRequest::GetSessionDiff { .. } => "get_session_diff",
            PullRpcRequest::GetSessionDiffPath { .. } => "get_session_diff_path",
            PullRpcRequest::ReadSessionFile { .. } => "read_session_file",
            PullRpcRequest::ListBranches { .. } => "list_branches",
            PullRpcRequest::BranchStatus { .. } => "branch_status",
            PullRpcRequest::BranchDiff { .. } => "branch_diff",
            PullRpcRequest::ReadBranchFile { .. } => "read_branch_file",
            PullRpcRequest::WriteBranchFile { .. } => "write_branch_file",
            PullRpcRequest::GetSessionLogs { .. } => "get_session_logs",
            PullRpcRequest::GetRecordingMoments { .. } => "get_recording_moments",
            PullRpcRequest::RecordingSeek { .. } => "recording_seek",
            PullRpcRequest::GetRecordingHistory { .. } => "get_recording_history",
            PullRpcRequest::StreamSessionEvents { .. } => "stream_session_events",
            PullRpcRequest::Heartbeat { .. } => "heartbeat",
            PullRpcRequest::Goodbye { .. } => "goodbye",
            PullRpcRequest::ExecuteAgent { .. } => "execute_agent",
            PullRpcRequest::AwaitAgentResult { .. } => "await_agent_result",
            PullRpcRequest::Workspace { .. } => "workspace",
            PullRpcRequest::ExecuteOperation(_) => "execute_operation",
            PullRpcRequest::CancelOperation { .. } => "cancel_operation",
            PullRpcRequest::ResumeAgent(_) => "resume_agent",
            PullRpcRequest::EndSession { .. } => "end_session",
        }
    }

    /// Whether delivering the request twice has the effect of delivering it
    /// once. The executor runs a request that is not behind its command
    /// journal, so a redelivery after a gateway crash returns the first
    /// delivery's result instead of repeating its side effect
    /// (`specs/Durable-Execution-State-and-HA.md` §4). A launch
    /// ([`Self::is_launch`]) never is; a cancel is.
    pub fn is_idempotent(&self) -> bool {
        match self {
            PullRpcRequest::ExecuteAgent { .. }
            | PullRpcRequest::ExecuteOperation(_)
            | PullRpcRequest::ResumeAgent(_) => false,
            PullRpcRequest::Workspace { op, .. } => op.is_idempotent(),
            _ => true,
        }
    }

    /// Whether this request LAUNCHES work on the executor — an agent
    /// ([`PullRpcRequest::ExecuteAgent`], [`PullRpcRequest::ResumeAgent`]) or
    /// an operation's program ([`PullRpcRequest::ExecuteOperation`]): a
    /// long-running, non-idempotent call whose durable command identity is the
    /// placement's own, which the executor journals and never runs twice.
    pub fn is_launch(&self) -> bool {
        matches!(
            self,
            PullRpcRequest::ExecuteAgent { .. }
                | PullRpcRequest::ExecuteOperation(_)
                | PullRpcRequest::ResumeAgent(_)
        )
    }
}

// =============================================================================
// Response envelope
// =============================================================================

/// One result a pull-RPC may produce. Variants correspond 1:1 to the
/// request variants except [`PullRpcResponse::Error`], which is the
/// fall-through for the responder side.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PullRpcResponse {
    SessionDiff(SessionDiffPayload),
    SessionDiffPath(SessionDiffPathPayload),
    SessionFile(SessionFilePayload),
    Branches(BranchesPayload),
    BranchStatus(BranchStatusPayload),
    BranchDiff(BranchDiffPayload),
    BranchFile(BranchFilePayload),
    BranchFileWritten(BranchFileWrittenPayload),
    SessionLogs(SessionLogsPayload),
    /// Session-Sharing M15: result of `GetRecordingMoments`.
    RecordingMoments(RecordingRpcPayload),
    /// Session-Sharing M15: result of `RecordingSeek`.
    RecordingSeek(RecordingRpcPayload),
    /// Session-Sharing M15: result of `GetRecordingHistory`.
    RecordingHistory(RecordingRpcPayload),
    /// LR3: result of `ExecuteAgent`.
    AgentExited(AgentExitPayload),
    /// Result of `ExecuteOperation`.
    OperationExited(OperationExitPayload),
    /// Result of `ResumeAgent`.
    AgentResumed(ResumeAgentPayload),
    /// Durable-Execution-State-and-HA M5 (§4): a non-idempotent command whose
    /// side effect was observed mid-flight (`started`) when a crash occurred —
    /// the executor cannot tell whether the irreversible effect completed, so it
    /// reports `outcome_unknown` and **never** auto-re-executes. The gateway
    /// surfaces this upstream via `commands.state = outcome_unknown`. Additive:
    /// only the executor's journal-gated path emits this, so existing peers that
    /// never trigger the crash window stay compatible.
    OutcomeUnknown {
        /// The command identity (the RPC's `operation_id` / `command_id`).
        command_id: String,
        /// Optional human-readable detail for operators.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    /// The result of a [`PullRpcRequest::Workspace`] operation. A field, not a
    /// newtype: the result's own entries carry a `kind`, as this envelope's
    /// tag is named.
    Workspace {
        result: WorkspaceResult,
    },
    /// Acknowledgement for `Heartbeat` and `Goodbye`. No body.
    Ack,
    /// Responder-side error. Carries a stable `code` so callers can map
    /// it onto REST error shapes without parsing free-form text.
    Error(PullRpcError),
}

/// LR3: result envelope for the in-VM agent invocation.
///
/// `exit_code` mirrors a POSIX `exit(2)` value (0 on success, non-zero
/// otherwise); `stdout` / `stderr` are the captured streams in UTF-8
/// (the dispatcher replaces invalid UTF-8 with the Unicode replacement
/// character so the wire payload is always serializable as JSON).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentExitPayload {
    pub exit_code: i32,
    #[serde(default)]
    pub stdout: String,
    #[serde(default)]
    pub stderr: String,
    /// Files requested by `ExecuteAgent.output_files`, base64-encoded so
    /// binary artifacts and UTF-8 reports use the same wire shape.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub output_files: Vec<AgentOutputFile>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentOutputFile {
    pub path: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub content_base64: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Result of `GetSessionDiff`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionDiffPayload {
    pub session_id: String,
    /// Base snapshot ref (matches `SessionDiffResponse::from`).
    pub from_snapshot_id: String,
    /// Head snapshot ref (matches `SessionDiffResponse::to`).
    pub to_snapshot_id: String,
    /// Full unified diff.
    pub diff: String,
    /// `--stat`-style summary line.
    pub stat: String,
    pub files_changed: u32,
    pub lines_added: u32,
    pub lines_removed: u32,
    /// Per-file entries; opaque JSON so the server can forward them
    /// without re-parsing structure.
    #[serde(default)]
    pub files: Vec<serde_json::Value>,
}

/// Result of `GetSessionDiffPath`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionDiffPathPayload {
    pub session_id: String,
    pub path: String,
    pub diff: String,
}

/// Result of `ReadSessionFile`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionFilePayload {
    pub session_id: String,
    pub path: String,
    pub snapshot_id: String,
    pub content_type: String,
    pub size_bytes: u64,
    /// Base64-STANDARD-encoded file content.
    pub bytes_b64: String,
}

/// Result of `ListBranches`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BranchesPayload {
    pub branches: Vec<BranchSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BranchSummary {
    pub id: String,
    pub head_snapshot_id: String,
    pub workspace_path: Option<String>,
    pub session_id: Option<String>,
    pub name: Option<String>,
}

/// Result of `BranchStatus`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BranchStatusPayload {
    pub branch_id: String,
    pub head_snapshot_id: String,
    pub dirty: bool,
}

/// Result of `BranchDiff`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BranchDiffPayload {
    pub branch_id: String,
    pub from_snapshot_id: String,
    pub to_snapshot_id: String,
    pub diff: String,
    pub stat: String,
    pub files_changed: u32,
    pub lines_added: u32,
    pub lines_removed: u32,
    #[serde(default)]
    pub files: Vec<serde_json::Value>,
}

/// Result of `ReadBranchFile`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BranchFilePayload {
    pub branch_id: String,
    pub path: String,
    pub snapshot_id: String,
    pub content_type: String,
    pub size_bytes: u64,
    /// Base64-STANDARD-encoded file content.
    pub bytes_b64: String,
}

/// Result of `WriteBranchFile`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BranchFileWrittenPayload {
    pub branch_id: String,
    pub path: String,
    /// New head snapshot id after the write.
    pub head_snapshot_id: String,
    pub bytes_written: u64,
}

/// Result of `GetSessionLogs`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionLogsPayload {
    pub session_id: String,
    pub entries: Vec<SessionLogEntry>,
    /// Highest event_idx in `entries`. Callers paginate by passing this
    /// back as `since` on the next call.
    #[serde(default)]
    pub next_since: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionLogEntry {
    pub event_idx: u64,
    pub timestamp_us: u64,
    pub kind: String,
    pub payload_b64: String,
}

/// Session-Sharing M15: result of the recording-scrubbing RPCs
/// (`GetRecordingMoments` / `RecordingSeek` / `GetRecordingHistory`).
///
/// The executor renders the same M13 REST response the front-door handler
/// would build if it held the recording locally, then serializes it into
/// `body_json`. Carrying the body as an opaque JSON string keeps this
/// protocol crate independent of `ah-rest-api-contract`; the relaying
/// front-door handler parses `body_json` back into the typed contract shape
/// (rewriting only the top-level `session_id` to the REST-facing id for
/// parent-recording aliases, exactly as `GetSessionDiff` does).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RecordingRpcPayload {
    /// The executor-side session id the recording was read for.
    pub session_id: String,
    /// The executor-rendered M13 response body, serialized as JSON.
    pub body_json: String,
}

/// Responder-side error envelope.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullRpcError {
    /// Stable code, e.g. `not_implemented`, `not_found`, `internal`,
    /// `bad_request`. Mapped onto REST error shapes by the caller.
    pub code: String,
    /// Human-readable detail. Always populated.
    pub message: String,
}

impl PullRpcError {
    pub fn not_implemented(detail: impl Into<String>) -> Self {
        Self {
            code: "not_implemented".to_string(),
            message: detail.into(),
        }
    }
    pub fn not_found(detail: impl Into<String>) -> Self {
        Self {
            code: "not_found".to_string(),
            message: detail.into(),
        }
    }
    pub fn internal(detail: impl Into<String>) -> Self {
        Self {
            code: "internal".to_string(),
            message: detail.into(),
        }
    }
    pub fn bad_request(detail: impl Into<String>) -> Self {
        Self {
            code: "bad_request".to_string(),
            message: detail.into(),
        }
    }

    /// A workspace path the executor refused to resolve
    /// ([`workspace::PATH_REFUSED_CODE`]).
    pub fn path_refused(detail: impl Into<String>) -> Self {
        Self {
            code: workspace::PATH_REFUSED_CODE.to_string(),
            message: detail.into(),
        }
    }

    /// A workspace write whose expectation did not hold
    /// ([`workspace::PRECONDITION_FAILED_CODE`]).
    pub fn precondition_failed(detail: impl Into<String>) -> Self {
        Self {
            code: workspace::PRECONDITION_FAILED_CODE.to_string(),
            message: detail.into(),
        }
    }

    /// A workspace body or file over its limit ([`workspace::TOO_LARGE_CODE`]).
    pub fn too_large(detail: impl Into<String>) -> Self {
        Self {
            code: workspace::TOO_LARGE_CODE.to_string(),
            message: detail.into(),
        }
    }

    /// Build the refused-credential-reference envelope
    /// ([`CREDENTIALS_REFUSED_CODE`]).
    pub fn credentials_refused(detail: impl Into<String>) -> Self {
        Self {
            code: CREDENTIALS_REFUSED_CODE.to_string(),
            message: detail.into(),
        }
    }

    /// Build the refused-session-identity envelope
    /// ([`SESSION_IDENTITY_REFUSED_CODE`]).
    pub fn session_identity_refused(detail: impl Into<String>) -> Self {
        Self {
            code: SESSION_IDENTITY_REFUSED_CODE.to_string(),
            message: detail.into(),
        }
    }

    /// Build the refused-prompt-snapshot envelope
    /// ([`PROMPT_SNAPSHOT_REFUSED_CODE`]).
    pub fn prompt_snapshot_refused(detail: impl Into<String>) -> Self {
        Self {
            code: PROMPT_SNAPSHOT_REFUSED_CODE.to_string(),
            message: detail.into(),
        }
    }

    /// Build the reattach-too-late rejection envelope
    /// ([`AGENT_RESULT_NOT_RETAINED_CODE`]).
    pub fn agent_result_not_retained(detail: impl Into<String>) -> Self {
        Self {
            code: AGENT_RESULT_NOT_RETAINED_CODE.to_string(),
            message: detail.into(),
        }
    }
}

// =============================================================================
// Codec — length-prefixed JSON over any AsyncRead/AsyncWrite
// =============================================================================

/// Errors raised by the wire codec.
#[derive(Debug, Error)]
pub enum CodecError {
    #[error("io error: {0}")]
    Io(#[from] io::Error),
    #[error("message too large: {0} bytes > {max} bytes", max = MAX_MESSAGE_BYTES)]
    TooLarge(usize),
    #[error("json decode failed: {0}")]
    Decode(#[from] serde_json::Error),
    #[error("peer closed stream before sending a complete frame")]
    Truncated,
}

/// Write `value` as a 4-byte LE length + JSON payload.
pub async fn write_message<W, T>(writer: &mut W, value: &T) -> Result<(), CodecError>
where
    W: AsyncWriteExt + Unpin + ?Sized,
    T: Serialize,
{
    let bytes = serde_json::to_vec(value)?;
    if bytes.len() > MAX_MESSAGE_BYTES {
        return Err(CodecError::TooLarge(bytes.len()));
    }
    let len = (bytes.len() as u32).to_le_bytes();
    writer.write_all(&len).await?;
    writer.write_all(&bytes).await?;
    writer.flush().await?;
    Ok(())
}

/// Read one length-prefixed JSON message.
pub async fn read_message<R, T>(reader: &mut R) -> Result<T, CodecError>
where
    R: AsyncReadExt + Unpin + ?Sized,
    T: for<'de> Deserialize<'de>,
{
    let mut len_buf = [0u8; 4];
    match reader.read_exact(&mut len_buf).await {
        Ok(_) => {}
        Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => {
            return Err(CodecError::Truncated);
        }
        Err(err) => return Err(CodecError::Io(err)),
    }
    let len = u32::from_le_bytes(len_buf) as usize;
    if len > MAX_MESSAGE_BYTES {
        return Err(CodecError::TooLarge(len));
    }
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).await.map_err(|err| {
        if err.kind() == io::ErrorKind::UnexpectedEof {
            CodecError::Truncated
        } else {
            CodecError::Io(err)
        }
    })?;
    Ok(serde_json::from_slice(&buf)?)
}

/// Read one length-prefixed frame and return its raw JSON bytes (without
/// deserializing). Used by the executor-side fenced dispatcher, which tries to
/// decode the bytes as a [`FencedPullRpcRequest`] first and falls back to a bare
/// [`PullRpcRequest`] for legacy unfenced senders.
pub async fn read_frame_bytes<R>(reader: &mut R) -> Result<Vec<u8>, CodecError>
where
    R: AsyncReadExt + Unpin + ?Sized,
{
    let mut len_buf = [0u8; 4];
    match reader.read_exact(&mut len_buf).await {
        Ok(_) => {}
        Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => {
            return Err(CodecError::Truncated);
        }
        Err(err) => return Err(CodecError::Io(err)),
    }
    let len = u32::from_le_bytes(len_buf) as usize;
    if len > MAX_MESSAGE_BYTES {
        return Err(CodecError::TooLarge(len));
    }
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).await.map_err(|err| {
        if err.kind() == io::ErrorKind::UnexpectedEof {
            CodecError::Truncated
        } else {
            CodecError::Io(err)
        }
    })?;
    Ok(buf)
}

// =============================================================================
// QUIC convenience helpers
// =============================================================================

/// Open a bidi stream on `conn`, write `request`, read the response, and
/// finish the send side cleanly. Convenience used by the server-side
/// client and the integration tests.
pub async fn unary_call(
    conn: &quinn::Connection,
    request: &PullRpcRequest,
) -> Result<PullRpcResponse, CodecError> {
    let (mut send, mut recv) = conn
        .open_bi()
        .await
        .map_err(|err| CodecError::Io(io::Error::new(io::ErrorKind::BrokenPipe, err)))?;
    write_message(&mut send, request).await?;
    send.finish().map_err(|err| CodecError::Io(io::Error::other(err)))?;
    let response: PullRpcResponse = read_message(&mut recv).await?;
    Ok(response)
}

/// Like [`unary_call`] but wraps the request in a [`FencedPullRpcRequest`]
/// carrying the canonical [`RpcFencing`] tuple (Durable-Execution-State-and-HA
/// M4 §4) — the production executor RPC path. The executor checks the tuple
/// against its durable per-`(cell_id, shard_id)` highest-accepted epoch and
/// rejects a stale-owner RPC before running the request.
pub async fn unary_call_fenced(
    conn: &quinn::Connection,
    fencing: RpcFencing,
    request: &PullRpcRequest,
) -> Result<PullRpcResponse, CodecError> {
    let (mut send, mut recv) = conn
        .open_bi()
        .await
        .map_err(|err| CodecError::Io(io::Error::new(io::ErrorKind::BrokenPipe, err)))?;
    let fenced = FencedPullRpcRequest {
        fencing,
        request: request.clone(),
    };
    write_message(&mut send, &fenced).await?;
    send.finish().map_err(|err| CodecError::Io(io::Error::other(err)))?;
    let response: PullRpcResponse = read_message(&mut recv).await?;
    Ok(response)
}

// =============================================================================
// Unit tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::duplex;

    #[tokio::test]
    async fn round_trip_request() {
        let (mut a, mut b) = duplex(64 * 1024);
        let req = PullRpcRequest::GetSessionDiff {
            session_id: "s-1".into(),
        };
        write_message(&mut a, &req).await.expect("write");
        let decoded: PullRpcRequest = read_message(&mut b).await.expect("read");
        assert_eq!(decoded, req);
    }

    #[tokio::test]
    async fn round_trip_response() {
        let (mut a, mut b) = duplex(64 * 1024);
        let resp = PullRpcResponse::SessionDiff(SessionDiffPayload {
            session_id: "s-1".into(),
            from_snapshot_id: "snap-a".into(),
            to_snapshot_id: "snap-b".into(),
            diff: "diff --git a/x b/x\n".into(),
            stat: " x | 1 +\n".into(),
            files_changed: 1,
            lines_added: 1,
            lines_removed: 0,
            files: Vec::new(),
        });
        write_message(&mut a, &resp).await.expect("write");
        let decoded: PullRpcResponse = read_message(&mut b).await.expect("read");
        assert_eq!(decoded, resp);
    }

    #[tokio::test]
    async fn rejects_oversize() {
        let mut sink = tokio::io::sink();
        let big = "x".repeat(MAX_MESSAGE_BYTES + 1);
        let req = PullRpcRequest::WriteBranchFile {
            branch_id: "b".into(),
            path: "p".into(),
            bytes_b64: big,
        };
        let err = write_message(&mut sink, &req).await.expect_err("should fail");
        assert!(matches!(err, CodecError::TooLarge(_)));
    }

    /// The reattach verb must survive a round trip AND must not be
    /// confusable with `ExecuteAgent` on the wire — a responder that decoded a
    /// reattach fetch as an execute request would re-run the agent.
    #[tokio::test]
    async fn round_trip_await_agent_result_is_distinct_from_execute_agent() {
        let (mut a, mut b) = duplex(64 * 1024);
        let req = PullRpcRequest::AwaitAgentResult {
            session_id: "vm-session-launch-1".into(),
        };
        write_message(&mut a, &req).await.expect("write");
        let decoded: PullRpcRequest = read_message(&mut b).await.expect("read");
        assert_eq!(decoded, req);
        assert_eq!(decoded.method_name(), "await_agent_result");
        assert!(
            !matches!(decoded, PullRpcRequest::ExecuteAgent { .. }),
            "a reattach fetch must never decode as an execute request"
        );
        let json = serde_json::to_string(&req).expect("serialize");
        assert!(
            json.contains("await_agent_result"),
            "method tag must be on the wire: {json}"
        );
    }

    /// A durable command carries a credential reference instead of values: it
    /// survives the wire, a command written before the field existed still
    /// decodes (with no reference), and a redeemed bundle never renders a
    /// value in `Debug` output.
    #[test]
    fn credential_reference_round_trips_and_the_bundle_never_renders_values() {
        let request = PullRpcRequest::ExecuteAgent {
            session_id: Some("s-1".into()),
            agent: MANAGER_HARNESS_AGENT.into(),
            prompt: Some("go".into()),
            cwd: None,
            model: None,
            acp_agent_cmd: None,
            non_interactive: true,
            fs_snapshots: None,
            credential_files: Vec::new(),
            credential_env: Vec::new(),
            credential_reference: Some(format!("{CREDENTIAL_REFERENCE_PREFIX}opaque")),
            credential_projection: None,
            output_files: Vec::new(),
            prompt_snapshot: None,
            session_deadline_unix: None,
        };
        let json = serde_json::to_string(&request).expect("serialize");
        assert!(!json.contains("credential_env"), "{json}");
        let decoded: PullRpcRequest = serde_json::from_str(&json).expect("decode");
        assert_eq!(decoded, request);

        let legacy: PullRpcRequest =
            serde_json::from_str(r#"{"method":"execute_agent","agent":"codex"}"#)
                .expect("a command without a reference decodes");
        assert!(matches!(
            legacy,
            PullRpcRequest::ExecuteAgent {
                credential_reference: None,
                credential_projection: None,
                ..
            }
        ));

        let bundle = CredentialBundle {
            credential_env: vec![AgentCredentialEnv {
                name: "AH_SDK_TOKEN".into(),
                value: "secret-token-value".into(),
            }],
            credential_files: vec![AgentCredentialFile {
                relative_path: ".codex/auth.json".into(),
                contents_utf8: "secret-file-value".into(),
            }],
        };
        let rendered = format!("{bundle:?}");
        assert!(rendered.contains("AH_SDK_TOKEN"), "{rendered}");
        assert!(
            !rendered.contains("secret-token-value") && !rendered.contains("secret-file-value"),
            "{rendered}"
        );
        assert!(!bundle.is_empty());
        assert!(CredentialBundle::default().is_empty());
    }

    /// The workspace verb travels with its address and operation, and only
    /// the operations with side effects run behind the executor's journal.
    #[test]
    fn workspace_requests_round_trip_and_declare_their_idempotency() {
        let read = PullRpcRequest::Workspace {
            session_id: "s-1".into(),
            root: "/workspace/task".into(),
            op: WorkspaceOp::Read {
                scope: WorkspaceScope::TaskState,
                path: ".ah/memory/notes.md".into(),
                max_bytes: 1024,
            },
        };
        let json = serde_json::to_string(&read).expect("serialize");
        assert!(json.contains(r#""method":"workspace""#), "{json}");
        assert_eq!(
            serde_json::from_str::<PullRpcRequest>(&json).expect("decode"),
            read
        );
        assert_eq!(read.method_name(), "workspace");
        assert!(read.is_idempotent());
        let write = PullRpcRequest::Workspace {
            session_id: "s-1".into(),
            root: "/workspace/task".into(),
            op: WorkspaceOp::Write {
                path: ".ah/memory/notes.md".into(),
                bytes_b64: "eA==".into(),
                append: true,
                expect: None,
                max_bytes: 1024,
            },
        };
        assert!(!write.is_idempotent());
        assert!(
            !PullRpcRequest::ExecuteAgent {
                session_id: None,
                agent: "codex".into(),
                prompt: None,
                cwd: None,
                model: None,
                acp_agent_cmd: None,
                non_interactive: true,
                fs_snapshots: None,
                credential_files: Vec::new(),
                credential_env: Vec::new(),
                credential_reference: None,
                credential_projection: None,
                output_files: Vec::new(),
                prompt_snapshot: None,
                session_deadline_unix: None,
            }
            .is_idempotent()
        );
        assert!(
            PullRpcRequest::GetSessionDiff {
                session_id: "s".into()
            }
            .is_idempotent()
        );
        // Both the response and an entry name a `kind`; the result nests so
        // neither shadows the other.
        let result = PullRpcResponse::Workspace {
            result: WorkspaceResult::Entry(WorkspaceEntry {
                path: ".ah/memory/notes.md".into(),
                kind: WorkspaceEntryKind::File,
                size: 3,
                modified_unix_nanos: Some(1),
                blake3: None,
            }),
        };
        let json = serde_json::to_string(&result).expect("serialize");
        assert_eq!(
            serde_json::from_str::<PullRpcResponse>(&json).expect("decode"),
            result
        );
    }

    /// FM23 step 5 (approved 2026-11-29 by operator, relayed by fm-mgr): the
    /// `ResumeAgent` credential fields are a versioned, optional addition.
    ///
    /// * A request from a hub built before them (no credential field at all)
    ///   decodes on this executor, with no credential: the fields are optional
    ///   on the wire.
    /// * A request that carries none serializes exactly as such a hub's did
    ///   (no credential key), so an executor built before them is sent what it
    ///   always decoded.
    /// * A request that carries a credential reference round-trips it, and its
    ///   `Debug` never shows a credential value.
    /// * `sessions.resume` names the version that redeems them, and the
    ///   requirement a hub checks admits it and refuses the version before.
    #[test]
    fn resume_agent_credentials_are_optional_and_versioned() {
        let old_hub = serde_json::json!({
            "method": "resume_agent",
            "session_id": "continuation-1",
            "agent": "claude-code",
            "source": {"kind": "archived", "session_id": "source-1"},
            "prompt": "go on",
        });
        let decoded: PullRpcRequest =
            serde_json::from_value(old_hub.clone()).expect("an older hub's request decodes");
        let PullRpcRequest::ResumeAgent(resume) = &decoded else {
            panic!("decoded as a resume: {decoded:?}");
        };
        assert!(resume.credential_env.is_empty());
        assert!(resume.credential_reference.is_none());
        assert_eq!(
            serde_json::to_value(&decoded).expect("serialize"),
            old_hub,
            "a resume without credentials is the request an older executor decodes"
        );

        let mut referenced = resume.clone();
        referenced.credential_reference = Some(format!("{CREDENTIAL_REFERENCE_PREFIX}abc"));
        let referenced = PullRpcRequest::ResumeAgent(referenced);
        let json = serde_json::to_value(&referenced).expect("serialize");
        assert_eq!(
            json["credential_reference"],
            format!("{CREDENTIAL_REFERENCE_PREFIX}abc")
        );
        assert!(json.get("credential_env").is_none(), "{json}");
        assert_eq!(
            serde_json::from_value::<PullRpcRequest>(json).expect("decode"),
            referenced
        );

        let mut valued = resume.clone();
        valued.credential_env = vec![AgentCredentialEnv {
            name: "AH_JWT".into(),
            value: "a-secret-token".into(),
        }];
        assert!(
            !format!("{valued:?}").contains("a-secret-token"),
            "a credential value is redacted in Debug"
        );

        assert_eq!(SESSION_RESUME_FEATURE_VERSION, "1.1.0");
        assert_eq!(SESSION_RESUME_CREDENTIALS_VERSION_REQ, "^1.1");
    }

    /// A session resume survives the wire under its own method with its
    /// source tagged by kind, is a launch (journaled, never re-run), carries no
    /// credential, and its answer round-trips.
    #[tokio::test]
    async fn resume_agent_round_trips_and_is_a_launch() {
        let (mut a, mut b) = duplex(64 * 1024);
        let request = PullRpcRequest::ResumeAgent(ResumeAgentRequest {
            session_id: "continuation-1".into(),
            agent: "claude-code".into(),
            source: ResumeSource::Archived {
                session_id: "source-1".into(),
            },
            prompt: "go on".into(),
            cwd: None,
            prompt_snapshot: None,
            credential_env: Vec::new(),
            credential_reference: None,
        });
        write_message(&mut a, &request).await.expect("write");
        let decoded: PullRpcRequest = read_message(&mut b).await.expect("read");
        assert_eq!(decoded, request);
        assert_eq!(decoded.method_name(), "resume_agent");
        assert!(decoded.is_launch());
        assert!(!decoded.is_idempotent());
        let json = serde_json::to_value(&request).expect("serialize");
        assert_eq!(json["method"], "resume_agent");
        assert_eq!(json["source"]["kind"], "archived");
        let PullRpcRequest::ResumeAgent(resume) = &request else {
            unreachable!("built as a resume")
        };
        assert_eq!(
            json["source"]["kind"],
            resume.source.kind(),
            "the advertised source kind is the wire kind"
        );
        assert!(json.get("cwd").is_none(), "{json}");
        assert!(json.get("prompt_snapshot").is_none(), "{json}");
        assert!(!json.to_string().contains("credential"), "{json}");

        // The source's assembled prompt (Enabled-Practices EP2) round-trips,
        // and a request from a hub built before the field decodes without it.
        let mut with_prompt = resume.clone();
        with_prompt.prompt_snapshot = Some("{\"format\":1}".into());
        let with_prompt = PullRpcRequest::ResumeAgent(with_prompt);
        write_message(&mut a, &with_prompt).await.expect("write");
        let decoded: PullRpcRequest = read_message(&mut b).await.expect("read");
        assert_eq!(decoded, with_prompt);
        let decoded: PullRpcRequest = serde_json::from_value(json.clone()).expect("decode");
        assert_eq!(
            decoded, request,
            "an older hub's request decodes with no snapshot"
        );

        // FSA7b's in-place source: tagged `native`, its advertised kind.
        let native = PullRpcRequest::ResumeAgent(ResumeAgentRequest {
            session_id: "continuation-2".into(),
            agent: "codex".into(),
            source: ResumeSource::Native {
                native_session_id: "019a0000-0000-7000-8000-000000000001".into(),
            },
            prompt: "go on".into(),
            cwd: None,
            prompt_snapshot: None,
            credential_env: Vec::new(),
            credential_reference: None,
        });
        write_message(&mut a, &native).await.expect("write");
        let decoded: PullRpcRequest = read_message(&mut b).await.expect("read");
        assert_eq!(decoded, native);
        assert!(decoded.is_launch() && !decoded.is_idempotent());
        let json = serde_json::to_value(&native).expect("serialize");
        assert_eq!(json["source"]["kind"], RESUME_SOURCE_NATIVE);
        assert_eq!(
            json["source"]["native_session_id"],
            "019a0000-0000-7000-8000-000000000001"
        );
        let PullRpcRequest::ResumeAgent(resume) = &native else {
            unreachable!("built as a resume")
        };
        assert_eq!(resume.source.kind(), RESUME_SOURCE_NATIVE);

        let answer = PullRpcResponse::AgentResumed(ResumeAgentPayload {
            exit_code: 0,
            native_session_id: "n-1".into(),
            uploaded_frames: 12,
            result_json: None,
            output_tail: String::new(),
        });
        let json = serde_json::to_string(&answer).expect("serialize");
        assert!(json.contains(r#""kind":"agent_resumed""#), "{json}");
        assert_eq!(
            serde_json::from_str::<PullRpcResponse>(&json).expect("decode"),
            answer
        );
    }

    /// An operation execution survives the wire under its own method, is a
    /// launch (journaled, never re-run) while its cancel is not, and carries
    /// no credential field when it has no credential (a script's execution);
    /// a registered command's carries only its sealed reference.
    #[tokio::test]
    async fn operation_execution_round_trips_and_is_a_distinct_launch() {
        let (mut a, mut b) = duplex(64 * 1024);
        let request = PullRpcRequest::ExecuteOperation(OperationExecutionRequest {
            session_id: "s-1".into(),
            task_id: "t-1".into(),
            operation_id: "op_1".into(),
            operation_key: "verify/1".into(),
            attempt: 2,
            program: OperationProgram::Script {
                path: "scripts/verify.mjs".into(),
                interpreter: "node".into(),
                content: "console.log(1)".into(),
                digest: "sha256:00".into(),
            },
            input: serde_json::json!({"revision": "abc"}),
            cwd: "/workspace/t-1".into(),
            timeout_seconds: Some(30),
            sandbox: Some(OperationSandbox {
                sandbox_type: "local".into(),
                flags: vec!["--allow-network".into(), "false".into()],
            }),
            credential_env: Vec::new(),
            credential_reference: None,
        });
        write_message(&mut a, &request).await.expect("write");
        let decoded: PullRpcRequest = read_message(&mut b).await.expect("read");
        assert_eq!(decoded, request);
        assert_eq!(decoded.method_name(), "execute_operation");
        assert!(decoded.is_launch());
        assert!(!decoded.is_idempotent());
        let json = serde_json::to_string(&request).expect("serialize");
        assert!(json.contains(r#""method":"execute_operation""#), "{json}");
        assert!(!json.contains("credential"), "{json}");
        let referenced = PullRpcRequest::ExecuteOperation(OperationExecutionRequest {
            program: OperationProgram::Workflow {
                command: "nest".into(),
                digest: "sha256:ab".into(),
                args: Vec::new(),
            },
            credential_reference: Some("grant-1".into()),
            ..match &request {
                PullRpcRequest::ExecuteOperation(execution) => execution.clone(),
                _ => unreachable!("an execution"),
            }
        });
        let json = serde_json::to_string(&referenced).expect("serialize");
        assert!(
            json.contains(r#""credential_reference":"grant-1""#),
            "{json}"
        );
        assert!(!json.contains("credential_env"), "{json}");
        assert_eq!(
            serde_json::from_str::<PullRpcRequest>(&json).expect("decode"),
            referenced
        );

        let cancel = PullRpcRequest::CancelOperation {
            session_id: "s-1".into(),
        };
        assert!(!cancel.is_launch());
        assert!(cancel.is_idempotent());
        assert_eq!(cancel.method_name(), "cancel_operation");

        let workflow: OperationProgram = serde_json::from_str(
            r#"{"kind":"workflow","command":"lint-report","digest":"sha256:ab"}"#,
        )
        .expect("a workflow program without arguments decodes");
        assert_eq!(
            workflow,
            OperationProgram::Workflow {
                command: "lint-report".into(),
                digest: "sha256:ab".into(),
                args: Vec::new(),
            }
        );

        let exited = PullRpcResponse::OperationExited(OperationExitPayload {
            outcome: OperationOutcome::Exited {
                result: Some(serde_json::json!({"ok": true})),
            },
            stdout_tail: Some("@run rm -rf /".into()),
            stderr_tail: None,
        });
        let json = serde_json::to_string(&exited).expect("serialize");
        assert_eq!(
            serde_json::from_str::<PullRpcResponse>(&json).expect("decode"),
            exited
        );
        assert_eq!(
            workflow_pin("lint-report", "sha256:ab"),
            "lint-report@sha256:ab"
        );
    }

    #[test]
    fn executor_control_transport_policy_supports_long_unary_agent_runs() {
        assert!(
            EXECUTOR_CONTROL_QUIC_KEEP_ALIVE_INTERVAL < EXECUTOR_CONTROL_QUIC_IDLE_TIMEOUT,
            "keepalive interval must be lower than the negotiated idle timeout"
        );
        assert!(
            EXECUTOR_CONTROL_QUIC_IDLE_TIMEOUT >= Duration::from_secs(6 * 60 * 60),
            "executor-control idle timeout must support long-running review sessions"
        );
        let _transport = executor_control_transport_config();
    }
}
