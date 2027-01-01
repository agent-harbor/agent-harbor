// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M10 — AHR upstream recording streaming contract.
//!
//! `POST /api/v1/sessions/{id}/recording/append` and
//! `POST /api/v1/sessions/{id}/recording/finalize` request/response shapes.

use serde::{Deserialize, Serialize};

/// Body for `POST /api/v1/sessions/{id}/recording/append`.
///
/// `frames` is a concatenation of length-prefixed AHR record frames in the
/// same on-disk wire layout described in `ah-agent-record.md`. Each frame
/// is `u32 little-endian length || record_bytes`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct RecordingAppendRequest {
    #[serde(with = "serde_bytes")]
    pub frames: Vec<u8>,
    #[serde(alias = "lastEventSeq")]
    pub last_event_seq: u64,
}

/// Response for `POST /api/v1/sessions/{id}/recording/append`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct RecordingAppendResponse {
    pub acknowledged_seq: u64,
}

/// Body for `POST /api/v1/sessions/{id}/recording/finalize`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct RecordingFinalizeRequest {
    pub final_event_seq: u64,
}

/// Response for `POST /api/v1/sessions/{id}/recording/finalize`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct RecordingFinalizeResponse {
    pub finalized_at: String,
}

/// How an imported session relates to the session its
/// `parent_native_session_id` names (Fleet-Session-Archive.md §3, "Sub-agents
/// and forks").
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum ImportParentRelation {
    /// A sub-agent the parent spawned (Claude Code `subagents/`, a Codex
    /// spawned thread, an OpenCode child session).
    SubAgent,
    /// A fork of the parent (Claude Code `fork-context-ref`, Codex
    /// `forked_from_id`).
    Fork,
}

impl ImportParentRelation {
    /// The stored spelling (`imported_sessions.parent_relation`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SubAgent => "sub_agent",
            Self::Fork => "fork",
        }
    }
}

/// The length and SHA-256 of a prefix of the covered native bytes
/// (Fleet-Session-Archive.md §3, "Native-file check").
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct NativePrefix {
    /// The length the server stored for this session.
    pub len: u64,
    /// Lowercase hex SHA-256 of the first `len` covered bytes now, or of all
    /// of them when there are fewer.
    pub sha256: String,
}

/// Body of `POST /api/v1/sessions/import`: register an agent-native session,
/// converted to AHR on its host, as an imported session
/// (Fleet-Session-Archive.md §3, "Registration").
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct SessionImportRequest {
    /// The agent that wrote the native session (`claude-code`, `codex`, …).
    pub agent: String,
    /// The converter's source identity of the native session.
    pub native_session_id: String,
    /// The importing machine's device id (`ah_device_id::DeviceId`). Required
    /// when the request is authenticated with an API key; ignored when it is
    /// authenticated with a `session_import` token, whose executor id is the
    /// origin node.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    /// The importing host's name, for display.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_host: Option<String>,
    /// The native file or store path on the importing host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The working directory the session started in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Repository, branch and commit, where the native session states them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vcs: Option<crate::VcsInfo>,
    /// The earliest native record time (the session's start).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<chrono::DateTime<chrono::Utc>>,
    /// The latest native record time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<chrono::DateTime<chrono::Utc>>,
    /// The native id of the session this one is a sub-agent or fork of.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_native_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_relation: Option<ImportParentRelation>,
    /// The Agent Harbor session id of the parent, when Agent Harbor recorded
    /// it: the importing host's recorder ledger lists the parent's native id
    /// with the session that recorded it, and such a parent is never
    /// imported, so `parent_native_session_id` resolves to no imported
    /// session. Given only beside `parent_native_session_id`. The server links
    /// to it when it is a session of the caller's tenant, and otherwise
    /// registers the session without that link (Fleet-Session-Archive.md §3,
    /// "Sub-agents and forks").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,
    /// The native id of the session that continued this one (a Claude Code
    /// `continued-in` record).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continued_in_native_session_id: Option<String>,
    /// The import pipeline's `CONVERTER_VERSION`.
    pub converter_version: u32,
    /// Length of the covered native bytes now.
    pub native_len: u64,
    /// Lowercase hex SHA-256 of the covered native bytes now.
    pub native_sha256: String,
    /// The prefix check against the length the server stored, when the
    /// client knows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_prefix: Option<NativePrefix>,
    /// Whether the conversion is prefix-stable (FSA3 `prefix_stable`). A
    /// session that is not is re-imported in full whenever it changes, never
    /// appended to.
    #[serde(default = "default_prefix_stable")]
    pub prefix_stable: bool,
}

fn default_prefix_stable() -> bool {
    true
}

/// What a registration did (Fleet-Session-Archive.md §3, "Native-file
/// check").
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum SessionImportAction {
    /// A new key: the session was created; upload every frame.
    Created,
    /// Nothing changed; register again with `native_prefix`.
    Verify,
    /// Nothing changed; the recording is current.
    Unchanged,
    /// The native bytes grew: upload the frames past `acknowledged_seq`.
    Append,
    /// The recording was truncated: upload every frame again.
    Reimport,
}

/// Response of `POST /api/v1/sessions/import`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct SessionImportResponse {
    pub session_id: String,
    pub action: SessionImportAction,
    /// The recording's high-water mark: upload the frames past it.
    pub acknowledged_seq: u64,
    /// The stored `converter_version`.
    pub converter_version: u32,
    /// The stored length of the covered native bytes.
    pub native_len: u64,
    /// The stored SHA-256 of the covered native bytes.
    pub native_sha256: String,
    /// The executor id the session is keyed under.
    pub origin_node: String,
    /// The recording generation the upload must name: every
    /// `recording/append` and `recording/finalize` of this session carries it
    /// in the [`RECORDING_GENERATION_HEADER`] header, and one naming another
    /// generation (an upload a re-import superseded) is refused with `409`.
    /// Starts at 1 and rises with every `append` and `reimport`.
    pub recording_generation: u64,
}

/// The most keys one `POST /api/v1/sessions/import/held` request may name
/// (Fleet-Session-Archive.md §3, "Which of a host's sessions the server
/// holds"). A larger batch is refused with `400`, so one request costs a
/// bounded number of point lookups however large the archive is.
pub const SESSION_IMPORT_HELD_MAX_KEYS: usize = 500;

/// The request header in which the import routes' caller names its device id
/// (`POST /api/v1/sessions/import` and `/import/held`;
/// Fleet-Session-Archive.md §3, "Request limits of the import routes"). The
/// same header the direct-session and account-limits routes read
/// ([`crate::DIRECT_SESSION_ORIGIN_HEADER`]). The server counts an owner
/// credential's requests per device by it, before it reads the body, so the
/// client sends the body's `device_id` in it too.
pub const SESSION_IMPORT_DEVICE_ID_HEADER: &str = "x-ah-device-id";

/// One import key a host asks about: an agent and the native session id the
/// host registered it under. The origin node is the caller's own.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct SessionImportKey {
    /// The agent that wrote the native session (`claude-code`, `codex`, …).
    pub agent: String,
    /// The converter's source identity of the native session.
    pub native_session_id: String,
}

/// Body of `POST /api/v1/sessions/import/held`: which of these keys of the
/// caller's own origin the server holds.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct SessionImportHeldRequest {
    /// The asking machine's device id, read exactly as
    /// [`SessionImportRequest::device_id`] is: required with an API key,
    /// ignored with a `session_import` token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    /// At most [`SESSION_IMPORT_HELD_MAX_KEYS`] keys.
    pub sessions: Vec<SessionImportKey>,
}

/// What the server holds for one key.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct SessionImportHeld {
    pub agent: String,
    pub native_session_id: String,
    /// Whether the server holds a session under this key.
    pub held: bool,
    /// The rest is present only when `held`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// The stored `converter_version`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub converter_version: Option<u32>,
    /// The stored length of the covered native bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_len: Option<u64>,
    /// The stored SHA-256 of the covered native bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_sha256: Option<String>,
    /// The session's recording generation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recording_generation: Option<u64>,
    /// The recording's high-water mark (`0` without a recording index row).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acknowledged_seq: Option<u64>,
    /// Whether the recording was finalized. A held session whose recording is
    /// not is registered with its upload unfinished.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finalized: Option<bool>,
}

/// Response of `POST /api/v1/sessions/import/held`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct SessionImportHeldResponse {
    /// The origin node the keys were looked up under: the caller's.
    pub origin_node: String,
    /// One entry per requested key, in request order.
    pub sessions: Vec<SessionImportHeld>,
}

/// The request header that carries an imported session's recording
/// generation ([`SessionImportResponse::recording_generation`]) on its
/// `recording/append` and `recording/finalize` requests.
pub const RECORDING_GENERATION_HEADER: &str = "x-ah-recording-generation";

/// The largest request body `POST /api/v1/sessions/{id}/recording/append`
/// accepts: 64 MiB (`specs/Fleet-Session-Archive.md` §3 "Upload format").
///
/// The AHR record format bounds a frame only by its `u32` length, so the
/// route sets the bound. It is twice the largest frame an import writes
/// (`ah session import`'s `MAX_FRAME_PAYLOAD_BYTES`, 32 MiB), so a frame of
/// that size always fits in an append of its own; uploaders batch smaller
/// frames into far smaller appends (1 MiB for the import).
pub const RECORDING_APPEND_MAX_BODY_BYTES: usize = 64 * 1024 * 1024;

/// Body of `POST /api/v1/sessions/{id}/continuations`: register the
/// continuation of a recorded session (imported or live) that an executor ran
/// by resuming the session's archived recording in an agent
/// (Fleet-Session-Archive.md §5, "Archived session on any executor").
///
/// The continuation is a new session whose `continues_from` is `{id}`. It is
/// registered after the run, with a terminal status and no placement, and its
/// recording uploads through the standard `recording/append` and
/// `recording/finalize` routes.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct SessionContinuationRequest {
    /// The agent that ran the continuation (`claude-code`, `codex`, …).
    pub agent: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_version: Option<String>,
    /// The working directory the continuation ran in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// The agent-native session id the continuation resumed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_session_id: Option<String>,
    /// The executor's host name, for display.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<chrono::DateTime<chrono::Utc>>,
    /// How the run ended.
    #[serde(default)]
    pub outcome: SessionContinuationOutcome,
}

/// How a continuation's run ended; the session's terminal status.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum SessionContinuationOutcome {
    /// The agent exited successfully (status `completed`).
    #[default]
    Completed,
    /// The agent exited with a failure (status `failed`).
    Failed,
}

impl SessionContinuationOutcome {
    /// The stored session status.
    pub fn status(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Failed => "failed",
        }
    }
}

/// Response of `POST /api/v1/sessions/{id}/continuations`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct SessionContinuationResponse {
    /// The continuation's session id; upload its recording under it.
    pub session_id: String,
    /// The session it continues.
    pub continues_from: String,
}

/// Request of `POST /api/v1/sessions/{id}/continuations/launch`: resume the
/// session's archived recording on one of the caller's enrolled executors
/// (Fleet-Session-Archive.md §5, "Executor targeting").
///
/// The server places a new session, the continuation, on `executor` and asks
/// it over the enrollment control channel to download `{id}`'s recording,
/// install a native session for `agent` and run one non-interactive turn of
/// the agent's resume with `prompt` under `ah agent record`. The executor
/// uploads the continuation's recording itself.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct SessionContinuationLaunchRequest {
    /// The enrolled executor that resumes the session (its executor id).
    pub executor: String,
    /// The agent to resume in: `claude-code` or `codex`.
    pub agent: String,
    /// The turn the resumed agent takes.
    pub prompt: String,
    /// The working directory on the executor; the recording's by default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// A UUID the client chose for the continuation. A request repeated with
    /// the same id (a retry after a lost answer) returns that continuation
    /// instead of starting another; one naming another source is refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continuation_id: Option<String>,
}

/// Response of `POST /api/v1/sessions/{id}/continuations/launch` (`202`):
/// the continuation, placed on its executor. Follow it with
/// `GET /api/v1/sessions/{session_id}` until its status is terminal; its
/// labels then carry the outcome ([`CONTINUATION_EXIT_CODE_LABEL`],
/// [`CONTINUATION_ERROR_CODE_LABEL`], …).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct SessionContinuationLaunchResponse {
    /// The continuation's session id.
    pub session_id: String,
    /// The session it continues.
    pub continues_from: String,
    /// The executor it was placed on.
    pub executor: String,
    /// Its status when answered (`queued` for a new continuation; a repeated
    /// request answers the current one).
    pub status: String,
}

/// The session label with the exit code of a launched continuation's
/// `ah agent record` (a decimal integer).
pub const CONTINUATION_EXIT_CODE_LABEL: &str = "agentHarbor.continuation.exitCode";
/// The session label with the agent-native session id a launched
/// continuation resumed on its executor.
pub const CONTINUATION_NATIVE_SESSION_LABEL: &str = "agentHarbor.continuation.nativeSessionId";
/// The session label with the number of recording frames a launched
/// continuation's executor uploaded.
pub const CONTINUATION_UPLOADED_FRAMES_LABEL: &str = "agentHarbor.continuation.uploadedFrames";
/// The session label with the stable code of a launched continuation's
/// refusal or failure (the executor's `PullRpcError.code`, or `transport`).
pub const CONTINUATION_ERROR_CODE_LABEL: &str = "agentHarbor.continuation.errorCode";
/// The session label with the human-readable detail of that refusal.
pub const CONTINUATION_ERROR_MESSAGE_LABEL: &str = "agentHarbor.continuation.errorMessage";
/// The session label naming the agent-native session a continuation resumes
/// in place, as `<agent>:<native-session-id>` (FSA7b). It is set when the
/// continuation is placed: such a continuation continues no session of the
/// server, so `continuesFrom` is empty.
pub const CONTINUATION_NATIVE_SOURCE_LABEL: &str = "agentHarbor.continuation.nativeSource";

/// What a person reads when they ask to resume an agent's own session in
/// place: the detail of the `503` of `POST /api/v1/native-sessions/resume`, and
/// what `ah session resume --native` prints. This release does not offer it.
pub const NATIVE_SESSION_RESUME_UNAVAILABLE: &str = "resuming an agent's own session in place is \
     not available in this release; start a new session instead, for example with \
     `ah task create`, and describe in its prompt what it should carry on";

/// Request of `POST /api/v1/native-sessions/resume`: resume, in place, an
/// agent-native session that Agent Harbor never recorded, on the enrolled
/// executor whose store holds it (`ah session resume --native <agent>:<id>
/// --executor <e>`, Fleet-Session-Archive.md §5 "Native session in place").
/// The server places a continuation on `executor` and asks it, over the
/// enrollment control channel, to run one non-interactive turn of the agent's
/// own resume with `prompt` in the session's recorded working directory under
/// `ah agent record`. The executor uploads the continuation's recording.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct NativeSessionResumeRequest {
    /// The enrolled executor whose store holds the session (its executor id).
    pub executor: String,
    /// The session's agent: `claude-code` or `codex`.
    pub agent: String,
    /// The agent's own session id (a Claude Code session id, a Codex thread
    /// id): a UUID.
    pub native_session_id: String,
    /// The turn the resumed agent takes.
    pub prompt: String,
    /// A UUID the client chose for the continuation. A request repeated with
    /// the same id answers that continuation instead of starting another; one
    /// naming another native session is refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continuation_id: Option<String>,
}

/// Response of `POST /api/v1/native-sessions/resume` (`202`): the
/// continuation, placed on its executor. Follow it with
/// `GET /api/v1/sessions/{session_id}` until its status is terminal; its
/// labels then carry the outcome, as for a launched continuation.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct NativeSessionResumeResponse {
    /// The continuation's session id.
    pub session_id: String,
    /// The executor it was placed on.
    pub executor: String,
    /// The agent it resumes in.
    pub agent: String,
    /// The native session it resumes in place.
    pub native_session_id: String,
    /// Its status when answered (`queued` for a new continuation; a repeated
    /// request answers the current one).
    pub status: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The launch request needs an executor, an agent and a prompt, and
    /// round-trips with its optional fields left out.
    #[test]
    fn continuation_launch_request_roundtrips() {
        let request: SessionContinuationLaunchRequest = serde_json::from_value(
            serde_json::json!({"executor": "e1", "agent": "codex", "prompt": "go"}),
        )
        .expect("minimal");
        assert_eq!(request.cwd, None);
        assert_eq!(request.continuation_id, None);
        let json = serde_json::to_value(&request).expect("serialize");
        assert!(json.get("cwd").is_none(), "{json}");
        let back: SessionContinuationLaunchRequest = serde_json::from_value(json).expect("back");
        assert_eq!(back, request);
        assert!(
            serde_json::from_value::<SessionContinuationLaunchRequest>(
                serde_json::json!({"agent": "codex", "prompt": "go"})
            )
            .is_err(),
            "the executor is required"
        );
    }

    /// The native resume request needs an executor, an agent, the native id
    /// and a prompt, and round-trips without its optional continuation id.
    #[test]
    fn native_session_resume_request_roundtrips() {
        let request: NativeSessionResumeRequest = serde_json::from_value(serde_json::json!({
            "executor": "e1", "agent": "claude-code",
            "native_session_id": "11111111-2222-4333-8444-555555555555", "prompt": "go",
        }))
        .expect("minimal");
        assert_eq!(request.continuation_id, None);
        let json = serde_json::to_value(&request).expect("serialize");
        assert!(json.get("continuation_id").is_none(), "{json}");
        let back: NativeSessionResumeRequest = serde_json::from_value(json).expect("back");
        assert_eq!(back, request);
        assert!(
            serde_json::from_value::<NativeSessionResumeRequest>(
                serde_json::json!({"executor": "e1", "agent": "codex", "prompt": "go"})
            )
            .is_err(),
            "the native session id is required"
        );
    }

    /// The continuation's outcome defaults to `completed` and is spelled in
    /// snake case, and the request round-trips.
    #[test]
    fn continuation_request_roundtrips_and_defaults_to_completed() {
        let request: SessionContinuationRequest =
            serde_json::from_value(serde_json::json!({"agent": "codex"})).expect("minimal");
        assert_eq!(request.outcome, SessionContinuationOutcome::Completed);
        assert_eq!(request.outcome.status(), "completed");
        let request = SessionContinuationRequest {
            outcome: SessionContinuationOutcome::Failed,
            cwd: Some("/w".to_string()),
            ..request
        };
        let json = serde_json::to_value(&request).expect("serialize");
        assert_eq!(json["outcome"], "failed");
        let back: SessionContinuationRequest = serde_json::from_value(json).expect("back");
        assert_eq!(back, request);
    }

    /// J1 — wire/contract round-trip for the append request/response.
    #[test]
    fn append_request_roundtrips_through_json() {
        let req = RecordingAppendRequest {
            frames: vec![0x01, 0x02, 0x03, 0xff, 0x00, 0x42],
            last_event_seq: 17,
        };
        let json = serde_json::to_string(&req).expect("serialize");
        let back: RecordingAppendRequest = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back, req);
    }

    #[test]
    fn append_response_roundtrips_through_json() {
        let resp = RecordingAppendResponse {
            acknowledged_seq: 99,
        };
        let json = serde_json::to_string(&resp).expect("serialize");
        let back: RecordingAppendResponse = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back, resp);
    }

    #[test]
    fn finalize_request_response_roundtrip() {
        let req = RecordingFinalizeRequest {
            final_event_seq: 250,
        };
        let json = serde_json::to_string(&req).unwrap();
        let back: RecordingFinalizeRequest = serde_json::from_str(&json).unwrap();
        assert_eq!(back, req);

        let resp = RecordingFinalizeResponse {
            finalized_at: "2026-05-01T00:00:00Z".to_string(),
        };
        let json = serde_json::to_string(&resp).unwrap();
        let back: RecordingFinalizeResponse = serde_json::from_str(&json).unwrap();
        assert_eq!(back, resp);
    }

    #[test]
    fn empty_frames_buffer_roundtrips() {
        let req = RecordingAppendRequest {
            frames: Vec::new(),
            last_event_seq: 0,
        };
        let json = serde_json::to_string(&req).unwrap();
        let back: RecordingAppendRequest = serde_json::from_str(&json).unwrap();
        assert_eq!(back, req);
    }

    /// FSA4: the import registration's wire shape is snake_case, a minimal
    /// body is prefix-stable by default, and the relation and action enums
    /// use the spellings Fleet-Session-Archive.md §3 names.
    #[test]
    fn session_import_wire_shape() {
        let minimal: SessionImportRequest = serde_json::from_value(serde_json::json!({
            "agent": "claude-code",
            "native_session_id": "abc",
            "converter_version": 1,
            "native_len": 10,
            "native_sha256": "0".repeat(64),
        }))
        .expect("a minimal registration decodes");
        assert!(minimal.prefix_stable);
        assert!(minimal.native_prefix.is_none() && minimal.parent_relation.is_none());
        assert!(minimal.parent_session_id.is_none());
        assert!(
            !serde_json::to_value(&minimal)
                .unwrap()
                .as_object()
                .unwrap()
                .contains_key("parent_session_id"),
            "an absent parent session id is not sent, so an older server reads the body"
        );

        let full: SessionImportRequest = serde_json::from_value(serde_json::json!({
            "agent": "codex",
            "native_session_id": "child",
            "parent_native_session_id": "parent",
            "parent_relation": "sub_agent",
            "parent_session_id": "recorded-parent",
            "converter_version": 2,
            "native_len": 20,
            "native_sha256": "1".repeat(64),
            "native_prefix": {"len": 10, "sha256": "2".repeat(64)},
            "prefix_stable": false,
        }))
        .expect("a full registration decodes");
        assert_eq!(full.parent_relation, Some(ImportParentRelation::SubAgent));
        assert_eq!(full.parent_session_id.as_deref(), Some("recorded-parent"));
        assert_eq!(ImportParentRelation::Fork.as_str(), "fork");
        assert!(!full.prefix_stable);
        let back: SessionImportRequest =
            serde_json::from_str(&serde_json::to_string(&full).unwrap()).unwrap();
        assert_eq!(back, full);

        let response = SessionImportResponse {
            session_id: "s".to_string(),
            action: SessionImportAction::Reimport,
            acknowledged_seq: 0,
            converter_version: 2,
            native_len: 20,
            native_sha256: "1".repeat(64),
            origin_node: "byo-x".to_string(),
            recording_generation: 2,
        };
        let json = serde_json::to_value(&response).unwrap();
        assert_eq!(json["action"], "reimport");
        assert_eq!(json["acknowledged_seq"], 0);
        assert_eq!(json["recording_generation"], 2);
    }
}
