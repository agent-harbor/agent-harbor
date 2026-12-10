// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The session registry's named operations on the daemon's session-write
//! request (`specs/Auto-Daemonization.md` § "Work that runs once per host",
//! the registry's other readers and writers). They are defined here so the
//! processes below `ah-cli` (the recorder, the TUI) can send them; `ah-cli`'s
//! `session_write` module re-exports them, and its tests pin the payload
//! [`registry_request_payload`] builds to the one its `SessionWriteRequest`
//! encodes.

use std::path::Path;

use serde::{Deserialize, Serialize};

/// The version of the session-write request (`ah-cli`'s
/// `SessionWriteRequest`). A daemon that speaks another one declines it.
pub const SESSION_WRITE_PROTOCOL_VERSION: u32 = 1;

/// A named operation on the session registry (`ah-cli`'s `SessionOp::Registry`): what
/// the processes on a hub's host other than the daemon read and write there.
/// Each names what the registry does, never SQL, and the daemon performs it
/// with the same code a SQLite host runs on its file
/// (`ah-cli`'s `daemon::session_writer::execute_registry`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "registry", rename_all = "snake_case")]
pub enum RegistryOp {
    /// The session's row: `Option<SessionRecord>`.
    Get { session_id: String },
    /// The session's persisted account affinity:
    /// `Option<SessionAccountAffinity>`.
    AccountAffinity { session_id: String },
    /// The live sessions per account: a map of counts.
    LiveAccountSessionCounts,
    /// The latest values of every account-limit window: `Vec<WindowValues>`.
    LatestLimitWindows,
    /// Re-bind a resumed session's account, moving it from dormant to
    /// resuming, with the launcher's own choice: `ResumedAccountBinding`.
    ResumeAccountAffinity {
        session_id: String,
        candidates: Vec<ah_local_db::ResumeAccountCandidate>,
        choice: Option<String>,
        at_ms: u64,
    },
    /// Complete resuming to live: `bool`, whether it was resuming.
    MarkResumedLive { session_id: String },
    /// Record the session's account affinity: `bool`, whether it was recorded.
    RecordAccountAffinity {
        session_id: String,
        affinity: ah_domain_types::SessionAccountAffinity,
    },
    /// Record the launch's workspace facts: `bool`, whether the row exists.
    RecordWorkspaceFacts {
        session_id: String,
        facts: ah_domain_types::WorkspaceFacts,
    },
    /// Append a `log` event to the session's events (a launch's account
    /// notice): nothing.
    RecordAccountNotice { session_id: String, payload: String },
    /// Whether a live or resumable session uses the starting point: `bool`.
    StartingPointInUse { starting_point_id: String },
    /// Whether a live or resumable session uses the image artifact: `bool`.
    StartingPointArtifactInUse { artifact_identity: String },
    /// The cost lineage of a session whose agent reported `native_ids`
    /// (`ah_tui::lineage::resolve_lineage` over the registry's session
    /// events): `Option<CostLineage>`.
    CostLineage {
        session_id: String,
        native_ids: Vec<String>,
        resumed: bool,
    },
    /// Record a launch's spawn parentage and workspace on its session row
    /// (`ah-cli`'s sub-session reporting): `Option<(String, Vec<String>)>`,
    /// the session it was recorded on and its parents, `None` when there was
    /// nothing to record.
    RecordSpawnParentage {
        session_id: Option<String>,
        recorded_parents: Vec<String>,
        recipient: Option<String>,
        workspace_path: String,
    },
}

impl RegistryOp {
    /// Whether, on a hub with no daemon answering, this operation fails at
    /// once instead of queueing behind the handle's earlier writes. Every
    /// read does, and so do the two state transitions: a re-bind replayed
    /// later could re-bind a session another launch has resumed meanwhile,
    /// and completing resuming to live follows only a re-bind the daemon
    /// performed. So does the account binding: the store checks it against
    /// the session's governing data sources (SDS7), and the launch needs
    /// that answer before it runs. Only the records nothing waits on queue:
    /// the workspace facts and the account notice.
    pub fn fails_fast(&self) -> bool {
        !matches!(
            self,
            Self::RecordWorkspaceFacts { .. } | Self::RecordAccountNotice { .. }
        )
    }
}

/// The JSON of a session-write request carrying registry operation `op`
/// for the daemon that owns `database`, exactly as `ah-cli`'s
/// `SessionWriteRequest` with `SessionOp::Registry(op)` encodes it.
///
/// # Errors
///
/// The operation could not be encoded.
pub fn registry_request_payload(
    database: &Path,
    run_id: &str,
    op: &RegistryOp,
) -> serde_json::Result<Vec<u8>> {
    #[derive(Serialize)]
    #[serde(tag = "op", rename_all = "snake_case")]
    enum Op<'a> {
        Registry(&'a RegistryOp),
    }
    #[derive(Serialize)]
    struct Request<'a> {
        version: u32,
        database: &'a Path,
        run_id: &'a str,
        reviewers: [&'a str; 0],
        launch_baseline_wait_ms: Option<u64>,
        op: Op<'a>,
    }
    serde_json::to_vec(&Request {
        version: SESSION_WRITE_PROTOCOL_VERSION,
        database,
        run_id,
        reviewers: [],
        launch_baseline_wait_ms: None,
        op: Op::Registry(op),
    })
}

/// What a daemon's reply to a registry operation says: the operation's value
/// (`Ok`), or why it was not performed (`Err`), from the reply's JSON
/// (`ah-cli`'s `SessionWriteReply`).
pub fn registry_reply_value(reply: serde_json::Value) -> Result<serde_json::Value, String> {
    let kind = reply.get("reply").and_then(serde_json::Value::as_str).unwrap_or("");
    match kind {
        "registry" => Ok(reply.get("value").cloned().unwrap_or(serde_json::Value::Null)),
        "failed" | "unsupported" => Err(reply
            .get("message")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("the daemon did not perform the operation")
            .to_string()),
        "data_source_policy_refused" => Err(format!(
            "the session's governing data sources refuse it: {}",
            reply.get("refusal").map(ToString::to_string).unwrap_or_default()
        )),
        other => Err(format!(
            "the daemon answered a {other:?} reply to a registry operation"
        )),
    }
}
