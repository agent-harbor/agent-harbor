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
//! reverse stream open on which the server asks it to attach to or diff such
//! a session. The registration carries only what a server needs to list the
//! session: the agent, the status and the times — never a working directory or
//! a prompt.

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

/// The answer of a reverse-stream `diff` or `logs` request
/// (`POST /api/v1/daemon-channel/{requestId}`): the status and body the
/// daemon's own `GET /api/v1/sessions/{id}/diff` or `…/logs` answered.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonDiffAnswer {
    pub status: u16,
    pub body: serde_json::Value,
}
