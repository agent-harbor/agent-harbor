// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The frames of `GET /api/v1/inbox/events`, the inbox's change stream
//! (`specs/REST-Service/API.md` § Inbox, "The inbox stream"; Hub Hot-Path
//! Performance HHP-M3).
//!
//! The stream notifies; it does not carry items. A reader keeps its items
//! from `GET /api/v1/inbox`, and reads it again on a `resync` frame, on a
//! `changed` frame, and at `nextChangeAt`. Ranking moves with time (cache
//! warmth, budget windows), so only a fresh read orders the items.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// The SSE `event` of a [`InboxChanged`] frame.
pub const INBOX_CHANGED_SSE_EVENT: &str = "changed";

/// The SSE `event` of a [`InboxResync`] frame.
pub const INBOX_RESYNC_SSE_EVENT: &str = "resync";

/// What changed in the caller's inbox since the stream's previous frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct InboxChanged {
    /// The server process' stream epoch: a frame id of another epoch (a
    /// restart) is not a position in this stream.
    pub epoch: String,
    /// The frame's number in this connection, from 1 (the `resync` frame).
    pub seq: u64,
    /// Items listed now that were not.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub entered: Vec<String>,
    /// Items no longer listed, whatever ended them: answered, dismissed, the
    /// session gone or ended, folded into another item. A scheduler ends its
    /// claim on such an item.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub left: Vec<String>,
    /// Items still listed whose claim changed (taken, renewed, released or
    /// lapsed).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub claims: Vec<String>,
    /// Why the frame was sent: any of `entered`, `left`, `claim`, `rank`
    /// (the order or an item's content changed), `cursor`.
    pub reasons: Vec<InboxChangeReason>,
    /// When the inbox's order changes next with no event, as
    /// `GET /api/v1/inbox`'s `nextChangeAt`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_change_at: Option<DateTime<Utc>>,
    /// The caller's cursors that moved, with reason `cursor`
    /// (`specs/REST-Service/API.md` § "Inbox cursors"): a front-end showing a
    /// cursor's item follows a move made in another.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cursors: Vec<crate::InboxCursorPosition>,
}

/// One reason of an [`InboxChanged`] frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub enum InboxChangeReason {
    Entered,
    Left,
    Claim,
    Rank,
    /// One of the caller's inbox cursors moved (`cursors`).
    Cursor,
}

/// The reader must read `GET /api/v1/inbox` again: the stream starts, or it
/// cannot say what changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct InboxResync {
    pub epoch: String,
    pub seq: u64,
    pub reason: InboxResyncReason,
    /// As [`InboxChanged::next_change_at`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_change_at: Option<DateTime<Utc>>,
}

/// Why a [`InboxResync`] was sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub enum InboxResyncReason {
    /// A new connection, without a `Last-Event-ID`.
    Connected,
    /// A reconnection: the stream keeps no history of a caller's inbox, so a
    /// reconnect (of this epoch or another) reads the inbox again.
    Reconnected,
    /// The inbox could not be read for a while; it can be again.
    Recovered,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_serialize_in_camel_case_without_empty_lists() {
        let changed = InboxChanged {
            epoch: "e1".into(),
            seq: 2,
            entered: Vec::new(),
            left: vec!["s@1".into()],
            claims: Vec::new(),
            reasons: vec![InboxChangeReason::Left],
            next_change_at: None,
            cursors: Vec::new(),
        };
        assert_eq!(
            serde_json::to_value(&changed).expect("json"),
            serde_json::json!({"epoch": "e1", "seq": 2, "left": ["s@1"], "reasons": ["left"]})
        );
        let resync = InboxResync {
            epoch: "e1".into(),
            seq: 1,
            reason: InboxResyncReason::Reconnected,
            next_change_at: None,
        };
        assert_eq!(
            serde_json::to_value(&resync).expect("json"),
            serde_json::json!({"epoch": "e1", "seq": 1, "reason": "reconnected"})
        );
    }
}
