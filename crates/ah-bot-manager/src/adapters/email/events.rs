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
    /// Whether the `Subject:` is authenticated: the verdict is a `Pass` whose
    /// verifying signature lists `Subject` in its `h=` tag, and the message
    /// has one `Subject:` field
    /// ([`super::client::DkimVerification::subject_signed`]). The dispatcher
    /// takes no command from the `Subject:` of a passing message without it.
    /// `false` from [`parse_email_event`]; set by
    /// [`Self::with_subject_signed`].
    pub subject_signed: bool,
    /// Whether how the body is read as MIME is authenticated: the verdict is
    /// a `Pass` with a verifying signature that lists `Content-Type` and
    /// `Content-Transfer-Encoding` in `h=`
    /// ([`super::client::DkimVerification::body_structure_signed`]). The
    /// dispatcher takes no command from the body of a passing message without
    /// it. `false` from [`parse_email_event`]; set by
    /// [`Self::with_body_structure_signed`].
    pub body_structure_signed: bool,
    /// Triggering thread id — the topmost References entry when
    /// present, else the in-reply-to, else the message-id (root of a
    /// new thread).  Used as the BoundedThread identifier.
    pub thread_id: String,
}

/// Build a [`ParsedEmailEvent`] from raw + UID + DKIM result, with an
/// unauthenticated `Subject:` ([`ParsedEmailEvent::subject_signed`]) and body
/// structure ([`ParsedEmailEvent::body_structure_signed`]).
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
        subject_signed: false,
        body_structure_signed: false,
        thread_id,
    })
}

impl ParsedEmailEvent {
    /// The same event, its `Subject:` authenticated when `subject_signed`
    /// (the verifier's [`super::client::DkimVerification::subject_signed`])
    /// and the verdict is a `Pass`: no other verdict authenticates a field.
    pub fn with_subject_signed(mut self, subject_signed: bool) -> Self {
        self.subject_signed = subject_signed && self.dkim == DkimResult::Pass;
        self
    }

    /// The same event, its body structure authenticated when
    /// `body_structure_signed` (the verifier's
    /// [`super::client::DkimVerification::body_structure_signed`]) and the
    /// verdict is a `Pass`.
    pub fn with_body_structure_signed(mut self, body_structure_signed: bool) -> Self {
        self.body_structure_signed = body_structure_signed && self.dkim == DkimResult::Pass;
        self
    }
}
