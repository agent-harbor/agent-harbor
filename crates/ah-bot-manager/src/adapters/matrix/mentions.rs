// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Matrix mention detection.
//!
//! Matrix supports two ways to "address" the bot in a room:
//!
//! 1. **Structured field** — the message's `content.m.mentions.user_ids`
//!    array carries the explicit list of mentioned mxids.  This is the
//!    canonical (Matrix v1.4+) form and the dispatcher checks it first.
//! 2. **Text-scan fallback** — the body contains the bot's mxid as a
//!    substring (e.g. `"@ahbot:test.local hello"`).  Older clients and
//!    plain-text bridges only carry the mention in the body.
//!
//! Both forms are matched case-sensitively (Matrix mxids are
//! case-sensitive per the spec).  An empty bot mxid never matches —
//! defensive: the dispatcher must populate the bot's mxid from the
//! install row.

use super::events::ParsedMatrixEvent;

/// Where the mention was detected.  Useful for telemetry and tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MentionScan {
    /// The event's `m.mentions.user_ids` array contained the bot mxid.
    StructuredField,
    /// The event's body contained the bot mxid as a substring.
    BodyText,
}

/// Test whether [`event`] addresses the bot identified by `bot_mxid`.
///
/// Returns `Some(scan)` when a mention is detected (the variant
/// indicates which rule fired), else `None`.
pub fn detect_mention(event: &ParsedMatrixEvent, bot_mxid: &str) -> Option<MentionScan> {
    if bot_mxid.is_empty() {
        return None;
    }
    // Structured field wins — newer clients use it.
    if event
        .mention_user_ids
        .iter()
        .any(|mxid| mxid == bot_mxid)
    {
        return Some(MentionScan::StructuredField);
    }
    // Fallback: scan the plain-text body.  Match the bot mxid as a
    // literal substring.  Matrix mxids start with `@`, contain `:`,
    // and only legal mxid characters; substring match is the
    // straightforward rule.
    if !event.body.is_empty() && event.body.contains(bot_mxid) {
        return Some(MentionScan::BodyText);
    }
    None
}
