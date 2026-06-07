// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Zulip Generic-webhook envelope parser.
//!
//! Zulip's "Generic incoming" webhook integration POSTs to a URL the
//! tenant pastes into AH's manager dashboard.  The URL includes a
//! shared secret that AH matches against
//! `install_metadata.webhook_secret`.  The payload shape is:
//!
//! ```json
//! {
//!   "bot_email": "agent-harbor-bot@acme.zulipchat.com",
//!   "trigger": "mention" | "stream_message" | "private_message",
//!   "message": {
//!     "id": 12345,
//!     "sender_id": 42,
//!     "sender_email": "alice@acme.zulipchat.com",
//!     "sender_full_name": "Alice",
//!     "stream_id": 7,          // present for type=stream
//!     "display_recipient": "general",  // stream NAME (for stream msgs)
//!                                       // or array of {id,email,full_name}
//!                                       // for private messages
//!     "subject": "design discussion",  // topic (stream messages only)
//!     "content": "@**Agent Harbor Bot** can you review this?",
//!     "type": "stream" | "private",
//!     "timestamp": 1700000000
//!   },
//!   ...
//! }
//! ```
//!
//! Returns `None` when the envelope is malformed or doesn't carry a
//! `message` object.

use serde_json::Value;

use super::client::ZULIP_CHANNEL_TYPE;

/// Chat-kind enum mirroring Slack's [`super::super::slack::events::ParsedChatKind`].
/// Adapter-local so this module stays free of ah-core deps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParsedZulipChatKind {
    /// Private 1:1 or group DM (Zulip `type: "private"`).
    Private,
    /// Stream:topic message (Zulip `type: "stream"`).
    Stream,
}

/// Result of parsing a Zulip Generic-webhook envelope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedZulipEvent {
    /// Numeric message id (used for idempotency).
    pub message_id: u64,
    /// Sender's numeric user id.
    pub sender_id: u64,
    /// Sender's email (optional; not present in all variants).
    pub sender_email: String,
    /// Sender's display name (`full_name`).
    pub sender_full_name: String,
    /// Stream id when the message is a stream message.  `None` for DMs.
    pub stream_id: Option<u64>,
    /// Stream NAME (Zulip's outbound `to` field uses names, not ids,
    /// for stream messages).
    pub stream_name: String,
    /// Topic subject (Zulip's `subject` field).  Empty for DMs.
    pub topic: String,
    /// Recipients for DMs (numeric user ids) — extracted from
    /// `display_recipient` when it's an array.  Empty for stream
    /// messages.
    pub dm_user_ids: Vec<u64>,
    /// Raw Markdown content.
    pub content: String,
    /// Chat kind.
    pub chat_kind: ParsedZulipChatKind,
    /// Unix-seconds timestamp.
    pub timestamp: i64,
    /// Channel-type identifier (`"zulip"`).
    pub channel_type: &'static str,
}

/// Parse a Zulip Generic-webhook envelope into [`ParsedZulipEvent`].
/// Returns `None` for malformed envelopes or envelopes without a
/// `message` object.
pub fn parse_inbound(raw: &Value) -> Option<ParsedZulipEvent> {
    let message = raw.get("message")?;
    let message_id = message.get("id").and_then(Value::as_u64)?;
    let sender_id = message.get("sender_id").and_then(Value::as_u64).unwrap_or(0);
    let sender_email = message
        .get("sender_email")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let sender_full_name = message
        .get("sender_full_name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let r#type = message.get("type").and_then(Value::as_str).unwrap_or("");

    let (chat_kind, stream_id, stream_name, topic, dm_user_ids) = match r#type {
        "stream" => {
            let sid = message.get("stream_id").and_then(Value::as_u64);
            let name = message
                .get("display_recipient")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let topic = message
                .get("subject")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            (ParsedZulipChatKind::Stream, sid, name, topic, Vec::new())
        }
        "private" => {
            let dm_ids = message
                .get("display_recipient")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.get("id").and_then(Value::as_u64))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            (ParsedZulipChatKind::Private, None, String::new(), String::new(), dm_ids)
        }
        // Unknown envelope kind — bail out.
        _ => return None,
    };

    let content = message
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let timestamp = message
        .get("timestamp")
        .and_then(Value::as_i64)
        .unwrap_or(0);

    Some(ParsedZulipEvent {
        message_id,
        sender_id,
        sender_email,
        sender_full_name,
        stream_id,
        stream_name,
        topic,
        dm_user_ids,
        content,
        chat_kind,
        timestamp,
        channel_type: ZULIP_CHANNEL_TYPE,
    })
}
