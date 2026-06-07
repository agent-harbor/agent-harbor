// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Matrix `/sync` response parser.
//!
//! The Matrix `/sync` endpoint returns a large JSON object grouping
//! events by room and by membership state:
//!
//! ```json
//! {
//!   "next_batch": "s12345_67890",
//!   "rooms": {
//!     "join": {
//!       "!room_id:server": {
//!         "timeline": {
//!           "events": [
//!             {
//!               "event_id": "$abc",
//!               "type": "m.room.message",
//!               "sender": "@alice:server",
//!               "origin_server_ts": 1700000000000,
//!               "content": {
//!                 "msgtype": "m.text",
//!                 "body": "@ahbot:server hello",
//!                 "m.mentions": { "user_ids": ["@ahbot:server"] }
//!               }
//!             }
//!           ]
//!         }
//!       }
//!     },
//!     "invite": {
//!       "!new_room:server": {
//!         "invite_state": {
//!           "events": [
//!             { "type": "m.room.member", "state_key": "@ahbot:server",
//!               "sender": "@alice:server",
//!               "content": { "membership": "invite" } }
//!           ]
//!         }
//!       }
//!     }
//!   }
//! }
//! ```
//!
//! M1's parser extracts:
//!
//! - One [`ParsedMatrixEvent`] per `m.room.message` event in any
//!   joined room's timeline.
//! - One [`ParsedMatrixInvite`] per `rooms.invite.*` entry (so the
//!   long-poll worker can auto-join).
//!
//! Other event types (`m.room.member` joins/leaves outside invites,
//! presence updates, account-data) are dropped — M1 only cares about
//! room messages + invitations.

use serde_json::Value;

use super::client::{MATRIX_CHANNEL_TYPE, MatrixSyncResponse};

/// One inbound `m.room.message` event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedMatrixEvent {
    /// Globally-unique event id (`$xxx`).
    pub event_id: String,
    /// Room id this event was sent in (`!xxx:server`).
    pub room_id: String,
    /// Sender's full mxid (`@alice:server`).
    pub sender: String,
    /// Plain-text body (always present for `m.text`).
    pub body: String,
    /// Optional HTML-formatted body
    /// (`format = "org.matrix.custom.html"`).
    pub formatted_body: String,
    /// `msgtype` field (`m.text`, `m.image`, `m.file`, ...).
    pub msgtype: String,
    /// Unix-seconds timestamp from `origin_server_ts` (millis ÷ 1000).
    pub timestamp: i64,
    /// User ids explicitly mentioned via the structured `m.mentions`
    /// property.
    pub mention_user_ids: Vec<String>,
    /// Channel-type identifier (`"matrix"`).
    pub channel_type: &'static str,
    /// M2: true when this event arrived in a room that the bot
    /// considers a DM — i.e. the joined member count is `<= 2` (the
    /// bot plus at most one other user).  Computed from the per-room
    /// `summary.m.joined_member_count` field in the `/sync` response.
    /// The dispatcher treats DM rooms as implicitly addressed (no
    /// mention required) so `/bind <token>` works without a mention.
    pub is_dm: bool,
}

/// One pending room invitation the bot has received.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedMatrixInvite {
    /// Room id being invited to.
    pub room_id: String,
    /// Optional inviter mxid (best-effort — extracted from the first
    /// `m.room.member` invite-state event).
    pub inviter: String,
}

/// Parse a [`MatrixSyncResponse`] into per-room events + per-room
/// invitations.
pub fn parse_sync_response(
    resp: &MatrixSyncResponse,
) -> (Vec<ParsedMatrixEvent>, Vec<ParsedMatrixInvite>) {
    let mut events = Vec::new();
    let mut invites = Vec::new();
    let rooms = &resp.rooms;

    // rooms.join.<room_id>.timeline.events[]
    if let Some(join) = rooms.get("join").and_then(Value::as_object) {
        for (room_id, room_obj) in join {
            let is_dm = detect_dm_room(room_obj);

            let Some(timeline_events) = room_obj
                .get("timeline")
                .and_then(|t| t.get("events"))
                .and_then(Value::as_array)
            else {
                continue;
            };
            for raw in timeline_events {
                if let Some(mut ev) = parse_message_event(room_id, raw) {
                    ev.is_dm = is_dm;
                    events.push(ev);
                }
            }
        }
    }

    // rooms.invite.<room_id>.invite_state.events[]
    if let Some(invite) = rooms.get("invite").and_then(Value::as_object) {
        for (room_id, room_obj) in invite {
            let inviter = extract_inviter(room_obj);
            invites.push(ParsedMatrixInvite {
                room_id: room_id.clone(),
                inviter,
            });
        }
    }

    (events, invites)
}

/// Parse a single raw timeline event into [`ParsedMatrixEvent`].
/// Returns `None` for non-`m.room.message` events (state events, redacts,
/// etc.).
pub fn parse_message_event(room_id: &str, raw: &Value) -> Option<ParsedMatrixEvent> {
    let event_type = raw.get("type").and_then(Value::as_str)?;
    if event_type != "m.room.message" {
        return None;
    }
    let event_id = raw.get("event_id").and_then(Value::as_str)?.to_string();
    let sender = raw.get("sender").and_then(Value::as_str)?.to_string();
    let content = raw.get("content")?;
    let msgtype = content
        .get("msgtype")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let body = content
        .get("body")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let formatted_body = content
        .get("formatted_body")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let timestamp = raw
        .get("origin_server_ts")
        .and_then(Value::as_i64)
        .map(|ms| ms / 1000)
        .unwrap_or(0);
    let mention_user_ids = content
        .get("m.mentions")
        .and_then(|m| m.get("user_ids"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    Some(ParsedMatrixEvent {
        event_id,
        room_id: room_id.to_string(),
        sender,
        body,
        formatted_body,
        msgtype,
        timestamp,
        mention_user_ids,
        channel_type: MATRIX_CHANNEL_TYPE,
        // `is_dm` is populated by `parse_sync_response` from the
        // per-room `summary.m.joined_member_count` field; on the
        // single-event path it defaults to `false` (callers that need
        // DM semantics use the higher-level entry point).
        is_dm: false,
    })
}

/// M2: detect whether the bot considers `room_obj` (a
/// `rooms.join.<room_id>` entry in the /sync response) to be a DM.
///
/// Signals (any one suffices):
///
/// 1. `summary.m.joined_member_count <= 2` (canonical; populated by
///    every modern Matrix server).
/// 2. `summary.m.heroes.len() <= 1` (heroes is the list of "other"
///    joined members — when there's only one, the room is effectively
///    a 1:1).
/// 3. The room's state shows at most 2 `m.room.member` events with
///    `membership = "join"` (covers the brief window after a fresh
///    join where the summary lags the state delta).
fn detect_dm_room(room_obj: &Value) -> bool {
    if let Some(n) = room_obj
        .get("summary")
        .and_then(|s| s.get("m.joined_member_count"))
        .and_then(Value::as_u64)
    {
        if n <= 2 {
            return true;
        }
    }
    if let Some(heroes) = room_obj
        .get("summary")
        .and_then(|s| s.get("m.heroes"))
        .and_then(Value::as_array)
    {
        if heroes.len() <= 1 {
            return true;
        }
    }
    let mut joined = 0u32;
    let mut saw_member_event = false;
    // Count joined members via the state delta + the timeline state
    // events.  Either path may carry the membership events on a fresh
    // join.
    for path in &["/state/events", "/timeline/events"] {
        if let Some(events) = room_obj.pointer(path).and_then(Value::as_array) {
            for ev in events {
                let ty = ev.get("type").and_then(Value::as_str).unwrap_or("");
                if ty != "m.room.member" {
                    continue;
                }
                saw_member_event = true;
                let mem = ev
                    .get("content")
                    .and_then(|c| c.get("membership"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if mem == "join" {
                    joined += 1;
                }
            }
        }
    }
    if !saw_member_event {
        // No state info available — fall back to "not a DM" so the
        // multi-user mention-required path applies.
        return false;
    }
    joined <= 2
}

/// Walk `rooms.invite.<room_id>.invite_state.events[]` looking for the
/// first `m.room.member` event whose content membership is `"invite"`.
/// Returns its `sender` field (the inviter mxid).
fn extract_inviter(room_obj: &Value) -> String {
    let Some(events) = room_obj
        .get("invite_state")
        .and_then(|s| s.get("events"))
        .and_then(Value::as_array)
    else {
        return String::new();
    };
    for ev in events {
        let is_member = ev
            .get("type")
            .and_then(Value::as_str)
            .map(|t| t == "m.room.member")
            .unwrap_or(false);
        if !is_member {
            continue;
        }
        let membership = ev
            .get("content")
            .and_then(|c| c.get("membership"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if membership != "invite" {
            continue;
        }
        if let Some(sender) = ev.get("sender").and_then(Value::as_str) {
            return sender.to_string();
        }
    }
    String::new()
}
