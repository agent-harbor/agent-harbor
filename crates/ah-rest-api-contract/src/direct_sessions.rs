// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Direct sessions and the local daemon's reverse stream
//! (`specs/REST-Service/API.md` `PUT /api/v1/sessions/{id}/direct`,
//! `GET /api/v1/daemon-channel`, `POST /api/v1/daemon-channel/{requestId}`;
//! `specs/Auto-Daemonization.md` § Daemon as local proxy items 5 and 6 and
//! § AHR streaming upstream, AD-AREQ1).
//!
//! A machine's local daemon registers each session that runs on it with every
//! server it is connected to, uploads the session's events there, and keeps a
//! reverse stream open on which the server asks it to attach to such a
//! session, diff it or read its files. The registration carries only what a
//! server needs to list the session: the agent, the status and the times —
//! never a working directory or a prompt.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::SessionStatus;

/// Request header naming the calling machine's device id: the origin of a
/// direct session, on its registration, its recording uploads and the reverse
/// stream. The same header the account-limits sync uses.
pub const DIRECT_SESSION_ORIGIN_HEADER: &str = "x-ah-device-id";

/// Path of the reverse stream, under `/api/v1`.
pub const DAEMON_CHANNEL_PATH: &str = "/daemon-channel";

/// The SSE event name of every reverse-stream request.
pub const DAEMON_CHANNEL_REQUEST_EVENT: &str = "request";

/// The content type of a daemon's attach answer: one length-prefixed JSON
/// `AttachOk`/`AttachErr`, then follower-protocol frames.
pub const DAEMON_ATTACH_STREAM_CONTENT_TYPE: &str = "application/vnd.ah.attach-stream";

/// The body of `PUT /api/v1/sessions/{id}/direct`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectSessionRegistration {
    /// The agent's name (`claude-code`, `codex`, …), when the daemon knows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// The session's status on its machine.
    pub status: SessionStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<DateTime<Utc>>,
    /// Set once `status` is terminal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<DateTime<Utc>>,
}

/// The answer of `PUT /api/v1/sessions/{id}/direct`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectSessionRegistered {
    pub session_id: String,
    /// The device id the session is registered from.
    pub origin: String,
}

/// The answer of a reverse-stream `diff`, `logs`, `files`, `fileMetadata`,
/// `fileContent` or `fileDiff` request
/// (`POST /api/v1/daemon-channel/{requestId}`): the status and body the
/// daemon's own `GET /api/v1/sessions/{id}/diff`, `…/logs`, `…/files`,
/// `…/files/{path}`, `…/files/content/{path}` or `…/diff/{path}` answered
/// (for `fileContent`, a success body is a [`DaemonFileContent`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonDiffAnswer {
    pub status: u16,
    pub body: serde_json::Value,
}

/// The largest JSON answer (`POST /api/v1/daemon-channel/{requestId}`) a
/// server accepts from a daemon.
pub const DAEMON_ANSWER_MAX_BYTES: usize = 16 * 1024 * 1024;

/// The largest file a reverse-stream `fileContent` answer carries, in bytes
/// before base64 encoding. The encoded answer has to fit
/// [`DAEMON_ANSWER_MAX_BYTES`]; a larger file is answered `413` with code
/// `file_too_large_for_relay` instead.
pub const DAEMON_FILE_CONTENT_MAX_BYTES: usize = 11 * 1024 * 1024;

/// The `body` of a successful reverse-stream `fileContent` answer: the file
/// the daemon's own `GET /api/v1/sessions/{id}/files/content/{path}` served.
/// The bytes are base64 (standard alphabet, padded) because the answer is
/// JSON and a file may be binary; the server decodes them and serves the raw
/// bytes, `Range` requests included, itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonFileContent {
    /// The file's path in the session's workspace (`x-ah-file-path`).
    pub path: String,
    /// The snapshot the content was read from (`x-ah-snapshot-id`).
    pub snapshot_id: String,
    pub content_type: String,
    pub bytes_b64: String,
}
