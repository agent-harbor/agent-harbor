// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ParsedEmailEvent` shape — the dispatcher's view of an inbound
//! email after MIME parsing + DKIM verification.
//!
//! Mirrors the per-adapter `Parsed<Network>Event` types
//! (`ParsedLinearEvent`, `ParsedGitHubEvent`, ...).  Carries every
//! field the dispatcher needs to: (a) route to a workspace via the
//! bindings store, (b) verify the sender is bound or allow-listed,
//! (c) construct a thread-preserving outbound reply.

use super::client::DkimResult;
use super::mime::ParsedEmail;

/// Parsed inbound email event handed to the dispatcher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedEmailEvent {
    /// IMAP UID the message lives at on the install's mailbox.
    /// Used by the dispatcher to mark-as-seen / move-to-folder once
    /// the agent has handled the message.  The HTTP-API client
    /// reuses the field for Mailpit's per-message id so the same
    /// dispatcher path works in tests.
    pub uid: u32,
    /// Full parsed MIME envelope.
    pub parsed: ParsedEmail,
    /// DKIM verification verdict.
    pub dkim: DkimResult,
    /// Triggering thread id — the topmost References entry when
    /// present, else the in-reply-to, else the message-id (root of a
    /// new thread).  Used as the BoundedThread identifier.
    pub thread_id: String,
}

/// Build a [`ParsedEmailEvent`] from raw + UID + DKIM result.
///
/// Returns `None` when the MIME parse fails entirely.
pub fn parse_email_event(uid: u32, raw: &[u8], dkim: DkimResult) -> Option<ParsedEmailEvent> {
    let parsed = ParsedEmail::parse(raw)?;
    let thread_id = if let Some(top) = parsed.references.first() {
        top.clone()
    } else if let Some(irt) = parsed.in_reply_to.as_ref() {
        irt.clone()
    } else {
        parsed.message_id.clone()
    };
    Some(ParsedEmailEvent {
        uid,
        parsed,
        dkim,
        thread_id,
    })
}
