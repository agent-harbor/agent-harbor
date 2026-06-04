// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Slack Events API envelope parser.
//!
//! The Slack Events API delivers JSON envelopes of the form:
//!
//! ```json
//! {
//!   "type": "event_callback",
//!   "team_id": "T...",
//!   "event": {
//!     "type": "message",
//!     "channel": "C...",
//!     "user":   "U...",
//!     "ts":     "1234567890.123",
//!     "text":   "hello",
//!     "blocks": [...],
//!     "channel_type": "im" | "channel" | "group" | "mpim",
//!     "thread_ts": "1234567890.000"   // only on threaded replies
//!   },
//!   "authorizations": [{"team_id":"T...","user_id":"UBOT","is_bot":true}],
//!   "event_id": "Ev...",
//!   "event_time": 1234567890
//! }
//! ```
//!
//! The special `url_verification` envelope (type-level handshake) is
//! handled at the webhook handler layer, BEFORE this parser runs.
//! [`parse_inbound`] focuses on `event_callback` envelopes for
//! `message.*` and `app_mention` events.
//!
//! Returns `None` for envelope types this milestone doesn't model
//! (block_actions, view_submission, slash commands — all deferred to
//! M2/M3).
//!
//! ## Output type
//!
//! The parser returns [`ParsedSlackEvent`] — a small, ah-core-free
//! shape carrying every field downstream consumers need.  The
//! rest-server layer translates this into `ah_core::communication::InboundMessage`
//! at dispatch time (kept there to avoid pulling ah-core into the
//! `ah-bot-manager` dependency graph; ah-core already depends on
//! ah-bot-manager).

use serde_json::Value;

use super::client::SLACK_CHANNEL_TYPE;

/// Chat-kind enum mirroring `ah_core::communication::ChatKind`.
/// Adapter-local so this module stays free of ah-core deps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParsedChatKind {
    /// 1:1 IM (Slack `D…`).
    Private,
    /// Public channel (Slack `C…`).
    Channel,
    /// Private channel / mpim (Slack `G…`).
    Group,
}

/// Result of parsing a Slack Events API envelope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedSlackEvent {
    /// Channel id the message lives in (Slack `event.channel`).
    pub channel: String,
    /// Channel kind (derived from id prefix + payload hint).
    pub chat_kind: ParsedChatKind,
    /// Sender's platform user id (Slack `event.user`).  Empty for
    /// events without a user (e.g. system events we don't model).
    pub user: String,
    /// Per-channel monotonic message id (Slack `event.ts`).
    pub ts: String,
    /// `thread_ts` when present (a threaded reply or the parent of
    /// one).  `None` for top-level messages outside threads.
    pub thread_ts: Option<String>,
    /// Plain-text body (Slack `event.text`).
    pub text: String,
    /// User ids surfaced via `<@U…>` substrings + `rich_text` user
    /// elements in `event.blocks`.  Sorted + deduped.
    pub mentions: Vec<String>,
    /// `event.team_id`.
    pub team_id: String,
    /// Slack-Chat M4: `event.enterprise_id` (or top-level
    /// `enterprise_id`) when the event originates from an Enterprise
    /// Grid workspace.  `None` for single-workspace installs.  Used by
    /// the dispatcher's `find_by_event` lookup to resolve the org-level
    /// install ahead of the per-team install.
    pub enterprise_id: Option<String>,
    /// `authorizations[0].user_id` when present (the bot's own id).
    pub bot_user_id: Option<String>,
    /// True when the event is `app_mention` (vs. plain `message`).
    pub is_app_mention: bool,
    /// Channel type identifier (`"slack"`).
    pub channel_type: &'static str,
    /// Unix-seconds timestamp parsed from `event.ts`'s integer part.
    pub timestamp: u64,
}

/// Parse a Slack `event_callback` envelope into [`ParsedSlackEvent`].
/// Returns `None` for unhandled envelope types.
pub fn parse_inbound(raw: &Value) -> Option<ParsedSlackEvent> {
    // We only handle `event_callback` envelopes.  `url_verification`
    // is short-circuited at the handler layer; everything else is
    // either out-of-scope for M1 or a future-milestone deliverable.
    let env_type = raw.get("type").and_then(Value::as_str)?;
    if env_type != "event_callback" {
        return None;
    }

    let event = raw.get("event")?;
    let event_type = event.get("type").and_then(Value::as_str)?;

    // M1 scope: handle `message` events (with their `im` / `channel`
    // / `group` / `mpim` variants distinguished by `channel_type`)
    // and `app_mention` events.  Subtypes like `message_changed`
    // are deferred.
    let is_message_kind = matches!(event_type, "message" | "app_mention");
    if !is_message_kind {
        return None;
    }
    if let Some(subtype) = event.get("subtype").and_then(Value::as_str) {
        if !subtype.is_empty() {
            return None;
        }
    }

    let channel = event.get("channel").and_then(Value::as_str)?.to_string();
    let user = event.get("user").and_then(Value::as_str).unwrap_or("").to_string();
    let ts = event.get("ts").and_then(Value::as_str).unwrap_or("").to_string();
    let text = event.get("text").and_then(Value::as_str).unwrap_or("").to_string();

    let chat_kind = infer_chat_kind(&channel, event.get("channel_type").and_then(Value::as_str));
    let thread_ts = event
        .get("thread_ts")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
        .map(|s| s.to_string());

    let mentions = collect_mentions(event);

    let team_id = raw.get("team_id").and_then(Value::as_str).unwrap_or("").to_string();

    // Slack-Chat M4: an Enterprise Grid envelope carries
    // `enterprise_id` either at the top level or under
    // `authorizations[0].enterprise_id`.  Either is authoritative; if
    // both are present they agree.
    let enterprise_id = raw
        .get("enterprise_id")
        .and_then(Value::as_str)
        .or_else(|| raw.pointer("/authorizations/0/enterprise_id").and_then(Value::as_str))
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());

    let bot_user_id = raw
        .pointer("/authorizations/0/user_id")
        .and_then(Value::as_str)
        .map(|s| s.to_string());

    let timestamp: u64 = ts.split('.').next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);

    Some(ParsedSlackEvent {
        channel,
        chat_kind,
        user,
        ts,
        thread_ts,
        text,
        mentions,
        team_id,
        enterprise_id,
        bot_user_id,
        is_app_mention: event_type == "app_mention",
        channel_type: SLACK_CHANNEL_TYPE,
        timestamp,
    })
}

fn infer_chat_kind(channel: &str, hint: Option<&str>) -> ParsedChatKind {
    if let Some(hint) = hint {
        return match hint {
            "im" => ParsedChatKind::Private,
            "channel" => ParsedChatKind::Channel,
            "group" => ParsedChatKind::Group,
            "mpim" => ParsedChatKind::Group,
            _ => fallback_from_prefix(channel),
        };
    }
    fallback_from_prefix(channel)
}

fn fallback_from_prefix(channel: &str) -> ParsedChatKind {
    match channel.chars().next() {
        Some('D') => ParsedChatKind::Private,
        Some('C') => ParsedChatKind::Channel,
        Some('G') => ParsedChatKind::Group,
        _ => ParsedChatKind::Group,
    }
}

fn collect_mentions(event: &Value) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();

    if let Some(text) = event.get("text").and_then(Value::as_str) {
        scan_text_mentions(text, &mut out);
    }
    if let Some(blocks) = event.get("blocks").and_then(Value::as_array) {
        for b in blocks {
            walk_block(b, &mut out);
        }
    }

    out.sort();
    out.dedup();
    out
}

fn scan_text_mentions(text: &str, out: &mut Vec<String>) {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i + 1 < bytes.len() {
        if bytes[i] == b'<' && bytes[i + 1] == b'@' {
            let start = i + 2;
            let mut end = start;
            while end < bytes.len() && bytes[end] != b'>' && bytes[end] != b'|' {
                end += 1;
            }
            if end < bytes.len() && end > start {
                let id = &text[start..end];
                if id.starts_with('U') || id.starts_with('W') || id.starts_with('B') {
                    out.push(id.to_string());
                }
                // skip to end of `<...>` if we hit `|`
                let mut close = end;
                while close < bytes.len() && bytes[close] != b'>' {
                    close += 1;
                }
                i = close + 1;
                continue;
            }
        }
        i += 1;
    }
}

fn walk_block(block: &Value, out: &mut Vec<String>) {
    if let Some(elements) = block.get("elements").and_then(Value::as_array) {
        for el in elements {
            walk_block(el, out);
        }
    }
    if block.get("type").and_then(Value::as_str) == Some("user") {
        if let Some(uid) = block.get("user_id").and_then(Value::as_str) {
            out.push(uid.to_string());
        }
    }
}
