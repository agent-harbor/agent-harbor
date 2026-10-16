// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! IMAP ingress bridge for the scoped email one-time-link channel
//! (Credential-Automation **CM4 / M23**).
//!
//! [`crate::email_link`] owns the correlation engine (DKIM/SPF allowlist, subject
//! shape, timing, single-use) but ships only the in-memory
//! [`RecordingInboundSource`](crate::email_link::RecordingInboundSource) test
//! double. This module adds the *real* ingress: an [`InboundEmailSource`] that
//! pulls raw RFC 5322 messages off a mailbox over IMAP (unseen / IDLE), parses
//! each into the [`InboundEmail`] shape `consume_matching` expects
//! (`authenticated_domain` / `from` / `subject` / `body`), and buffers them for
//! the authenticator to drain.
//!
//! ## Dependency boundary — why a local trait and not an `ah-bot-manager` dep
//!
//! The only real async IMAP client in the workspace lives in
//! `ah-bot-manager::adapters::email::imap` (`fetch_unseen_uids`, `fetch_uid`,
//! `mark_uid_seen`, `imap_idle_wait`). `ah-credentials` is the *library-first*
//! credential-storage crate; depending on `ah-bot-manager` would drag its whole
//! stack (`ah-local-db`, `sqlx`, `lettre`, `cfdkim`, `trust-dns-resolver`, the
//! conversational-channel machinery) into every consumer of this crate. There is
//! no cycle (`ah-bot-manager` does not depend on `ah-credentials`), so the edge is
//! *possible* — but it is the wrong altitude.
//!
//! Instead the ingress is defined against a **local** [`RawMailboxReader`] trait:
//! this crate owns the parse + correlate + buffer logic and stays
//! unit-testable with a canned fake, while the IMAP-backed implementation of
//! [`RawMailboxReader`] belongs in a crate that already carries the IMAP stack —
//! `ah-bot-manager` (which owns the `imap` module) or a thin top-level wiring
//! crate that depends on both. That adapter is ~20 lines: it calls
//! `fetch_unseen_uids` and `fetch_uid` for the raw bytes, runs `verify_dkim` to
//! fill [`RawInboundMessage::authenticated_domain`], and runs `mark_uid_seen` on
//! success. It is intentionally **not** in this crate so the dependency edge
//! stays out.
//!
//! ## Sender authentication contract
//!
//! Exactly as [`InboundEmail::authenticated_domain`] specifies, this bridge does
//! **not** re-implement DKIM/SPF. The [`RawMailboxReader`] layer (the real IMAP +
//! `cfdkim` reader in `ah-bot-manager`) performs verification and reports the
//! cryptographically-authenticated sending domain per message; the parser copies
//! that field through verbatim. Messages that failed authentication arrive with
//! `authenticated_domain = None` and are refused downstream by
//! [`PendingLinkStore::consume_matching`](crate::email_link::PendingLinkStore::consume_matching).
//!
//! ## NEXT (CM5): Gmail one-click forwarding automation
//!
//! The ingress above still assumes the user *manually* forwards each login email
//! to their secret [`InboundAddress`](crate::email_link::InboundAddress). CM5
//! removes that step by provisioning the forward automatically through the Gmail
//! API:
//!
//! 1. `users.settings.forwardingAddresses.create` — register the per-account AH
//!    inbound address as a Gmail forwarding target. Gmail emails a confirmation
//!    link to that address; because the address is AH-owned, AH **auto-confirms**
//!    by consuming the confirmation mail through this very IMAP ingress (the
//!    correlation engine treats it as a one-shot Gmail-domain link).
//! 2. `users.settings.filters.create` — create a filter
//!    `from:mail.anthropic.com` (and the other allow-listed login senders) with
//!    action `forward: <inbound address>`, so only login/verify mail is ever
//!    forwarded — never the user's whole inbox.
//!
//! This requires a **Google OAuth app** holding the `gmail.settings.sharing`
//! scope (forwarding-address + filter management), plus `gmail.settings.basic`.
//! Live Google OAuth is **out of scope here** and is deliberately not implemented
//! in this module — CM5 lands the OAuth client and the two REST calls above in the
//! wiring crate, reusing this ingress only for the auto-confirm step.

use std::collections::VecDeque;
use std::sync::Mutex;

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use crate::email_link::{InboundEmail, InboundEmailSource};

/// A raw message pulled off the mailbox by a [`RawMailboxReader`], carrying the
/// full RFC 5322 blob plus the sender-authentication verdict the mailbox layer
/// already computed.
///
/// `authenticated_domain` mirrors the contract of
/// [`InboundEmail::authenticated_domain`]: it is the DKIM/SPF-verified sending
/// domain as determined by the reader (the real IMAP + `cfdkim` reader in
/// `ah-bot-manager`), or `None` when authentication failed. This module trusts it
/// verbatim and never re-derives it from the `From:` header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawInboundMessage {
    /// Mailbox-side id (IMAP UID) — used to mark the message seen after ingest.
    pub uid: u32,
    /// The full RFC 5322 MIME blob.
    pub raw: Vec<u8>,
    /// The DKIM/SPF-authenticated sending domain, or `None` on auth failure.
    pub authenticated_domain: Option<String>,
}

/// A mailbox read failure surfaced by a [`RawMailboxReader`].
#[derive(Debug, thiserror::Error)]
pub enum MailboxError {
    /// The underlying transport (IMAP / relay) failed.
    #[error("mailbox transport error: {0}")]
    Transport(String),
}

/// The brokered raw-mailbox read seam. In production this is an IMAP-backed
/// reader living in a crate that already carries the async IMAP client
/// (`ah-bot-manager`): it runs `UID SEARCH UNSEEN` + `UID FETCH BODY[]`, verifies
/// DKIM/SPF to fill [`RawInboundMessage::authenticated_domain`], and
/// `UID STORE +FLAGS \Seen` on `mark_seen`. Unit tests supply a canned fake so no
/// live IMAP server is needed.
#[async_trait]
pub trait RawMailboxReader: Send + Sync {
    /// Fetch the currently-unseen raw messages for the bound inbound address.
    async fn fetch_unseen(&self) -> Result<Vec<RawInboundMessage>, MailboxError>;

    /// Mark a message consumed (IMAP `\Seen`) so a later poll does not re-deliver
    /// it. Idempotent.
    async fn mark_seen(&self, uid: u32) -> Result<(), MailboxError>;
}

/// An [`InboundEmailSource`] fed by a [`RawMailboxReader`].
///
/// [`Self::ingest_once`] drives one poll cycle: pull unseen raw messages, parse
/// each into an [`InboundEmail`], buffer the parsed messages FIFO, and mark the
/// source UIDs seen so the mailbox never re-delivers them. The buffered messages
/// are then drained one at a time through the synchronous
/// [`InboundEmailSource::poll`] that the correlation engine / authenticator call.
///
/// Splitting the async IMAP work ([`Self::ingest_once`]) from the synchronous
/// drain ([`InboundEmailSource::poll`]) keeps this type a drop-in replacement for
/// [`RecordingInboundSource`](crate::email_link::RecordingInboundSource): a
/// production supervisor runs `ingest_once` on an IDLE-driven tick while the
/// authenticator keeps polling the in-memory queue.
#[derive(Debug)]
pub struct ImapInboundSource<R: RawMailboxReader> {
    reader: R,
    queue: Mutex<VecDeque<InboundEmail>>,
}

impl<R: RawMailboxReader> ImapInboundSource<R> {
    /// Build an ingress over `reader` with an empty buffer.
    pub fn new(reader: R) -> Self {
        Self {
            reader,
            queue: Mutex::new(VecDeque::new()),
        }
    }

    /// Run one poll cycle at logical time `now`: fetch unseen raw messages, parse
    /// each into an [`InboundEmail`] (stamping `received_at = now`), buffer the
    /// parsed messages, and mark every fetched UID seen. Returns how many
    /// messages were buffered.
    ///
    /// Unparseable blobs are skipped (but still marked seen so they are not
    /// re-fetched forever). Messages missing an authenticated domain are still
    /// buffered — the correlation engine refuses them as `Unauthenticated`, which
    /// keeps the auth decision in one place.
    pub async fn ingest_once(&self, now: DateTime<Utc>) -> Result<usize, MailboxError> {
        let raw_messages = self.reader.fetch_unseen().await?;
        let mut buffered = 0usize;
        for raw in &raw_messages {
            if let Some(email) =
                parse_inbound_email(&raw.raw, raw.authenticated_domain.clone(), now)
            {
                self.queue.lock().expect("inbound queue poisoned").push_back(email);
                buffered += 1;
            }
            // Mark seen regardless of parse outcome: a blob we cannot parse must
            // not wedge the poll loop by reappearing on every cycle.
            self.reader.mark_seen(raw.uid).await?;
        }
        Ok(buffered)
    }
}

impl<R: RawMailboxReader> InboundEmailSource for ImapInboundSource<R> {
    fn poll(&self) -> Option<InboundEmail> {
        self.queue.lock().expect("inbound queue poisoned").pop_front()
    }
}

/// Parse a raw RFC 5322 blob into the [`InboundEmail`] shape the correlation
/// engine consumes.
///
/// Extracts the `From:` display address, the `Subject:`, and a body. The body is
/// the `text/plain` part when present (where magic-link / code emails keep the
/// clean, un-obfuscated link); it falls back to the `text/html` part otherwise.
/// `authenticated_domain` is passed through from the mailbox layer verbatim — this
/// function never re-derives it from headers. Returns `None` only when
/// `mail-parser` rejects the blob entirely.
pub fn parse_inbound_email(
    raw: &[u8],
    authenticated_domain: Option<String>,
    received_at: DateTime<Utc>,
) -> Option<InboundEmail> {
    let message = mail_parser::MessageParser::default().parse(raw)?;

    let from = message.from().and_then(first_address).unwrap_or_default();

    let subject = message.subject().map(str::to_string).unwrap_or_default();

    // Prefer the text/plain body; fall back to text/html. Magic-link emails keep
    // the usable link in the text part, so this order avoids extracting a logo /
    // tracking URL from the HTML alternative.
    let body = message
        .body_text(0)
        .map(|s| s.to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| message.body_html(0).map(|s| s.to_string()))
        .unwrap_or_default();

    Some(InboundEmail {
        authenticated_domain,
        from,
        subject,
        body,
        received_at,
    })
}

/// First email address out of a parsed `From:` header (ignoring display names and
/// grouped-address wrappers). Mirrors `ah-bot-manager`'s `address_to_list` idiom.
fn first_address(addr: &mail_parser::Address<'_>) -> Option<String> {
    match addr {
        mail_parser::Address::List(list) => {
            list.iter().find_map(|a| a.address.as_deref().map(str::to_string))
        }
        mail_parser::Address::Group(groups) => groups
            .iter()
            .flat_map(|g| g.addresses.iter())
            .find_map(|a| a.address.as_deref().map(str::to_string)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::email_link::{EmailLinkError, PendingLinkStore};
    use chrono::Duration;

    /// A canned-message fake reader: holds raw messages, returns the unseen ones,
    /// and records `mark_seen` so a second `fetch_unseen` yields nothing — the
    /// mailbox-level single-use that complements the correlation engine's own.
    struct FakeMailbox {
        messages: Mutex<Vec<RawInboundMessage>>,
        seen: Mutex<Vec<u32>>,
    }

    impl FakeMailbox {
        fn new(messages: Vec<RawInboundMessage>) -> Self {
            Self {
                messages: Mutex::new(messages),
                seen: Mutex::new(Vec::new()),
            }
        }
    }

    #[async_trait]
    impl RawMailboxReader for FakeMailbox {
        async fn fetch_unseen(&self) -> Result<Vec<RawInboundMessage>, MailboxError> {
            let seen = self.seen.lock().unwrap();
            Ok(self
                .messages
                .lock()
                .unwrap()
                .iter()
                .filter(|m| !seen.contains(&m.uid))
                .cloned()
                .collect())
        }

        async fn mark_seen(&self, uid: u32) -> Result<(), MailboxError> {
            self.seen.lock().unwrap().push(uid);
            Ok(())
        }
    }

    const CLAUDE_MAGIC_LINK: &[u8] = b"From: Anthropic <no-reply@mail.anthropic.com>\r\n\
To: alice.login-0123456789abcdefghijklmno0@mail.agent-harbor.test\r\n\
Subject: Sign in to Claude\r\n\
Date: Mon, 12 Oct 2026 09:00:00 +0000\r\n\
Content-Type: text/plain; charset=utf-8\r\n\
\r\n\
Click the link below to finish signing in to Claude:\r\n\
\r\n\
https://claude.ai/magic-link?token=abc123XYZ-one-time\r\n\
\r\n\
This link expires in 10 minutes. If you did not request it, ignore this email.\r\n";

    const CLAUDE_CODE_EMAIL: &[u8] = b"From: Anthropic <no-reply@mail.anthropic.com>\r\n\
To: alice.login-0123456789abcdefghijklmno0@mail.agent-harbor.test\r\n\
Subject: Your Claude verification code\r\n\
Content-Type: text/plain; charset=utf-8\r\n\
\r\n\
Your Claude verification code is 483920. It expires in 10 minutes.\r\n";

    fn claude_msg(raw: &[u8], uid: u32) -> RawInboundMessage {
        RawInboundMessage {
            uid,
            raw: raw.to_vec(),
            authenticated_domain: Some("mail.anthropic.com".to_string()),
        }
    }

    #[test]
    fn parses_claude_magic_link_into_inbound_email_shape() {
        let now = Utc::now();
        let email = parse_inbound_email(
            CLAUDE_MAGIC_LINK,
            Some("mail.anthropic.com".to_string()),
            now,
        )
        .expect("magic-link email parses");

        assert_eq!(email.from, "no-reply@mail.anthropic.com");
        assert_eq!(email.subject, "Sign in to Claude");
        assert_eq!(
            email.authenticated_domain.as_deref(),
            Some("mail.anthropic.com")
        );
        assert!(
            email.body.contains("https://claude.ai/magic-link?token=abc123XYZ-one-time"),
            "body carries the one-time link: {:?}",
            email.body
        );
        assert_eq!(email.received_at, now);
    }

    #[tokio::test]
    async fn ingests_and_extracts_link_then_consumes_single_use() {
        let now = Utc::now();
        let source =
            ImapInboundSource::new(FakeMailbox::new(vec![claude_msg(CLAUDE_MAGIC_LINK, 1)]));

        // One poll cycle buffers the parsed message.
        assert_eq!(source.ingest_once(now).await.unwrap(), 1);

        // Open a pending request correlating Anthropic's login email.
        let store = PendingLinkStore::new();
        let _nonce = store.open(
            "claude-acct",
            vec!["mail.anthropic.com".to_string()],
            Some("Sign in".to_string()),
            Duration::minutes(10),
            now,
        );

        // Drain the ingress and feed the correlation engine.
        let email = source.poll().expect("one message buffered");
        let resolved = store.consume_matching(&email, now).expect("link is correlated + extracted");
        assert_eq!(
            resolved.url.as_deref(),
            Some("https://claude.ai/magic-link?token=abc123XYZ-one-time")
        );
        assert_eq!(resolved.sender_domain, "mail.anthropic.com");
        assert!(resolved.code.is_none());

        // Single-use at the correlation layer: replay of the same email is refused.
        assert_eq!(
            store.consume_matching(&email, now),
            Err(EmailLinkError::Uncorrelated)
        );

        // Single-use at the mailbox layer: the UID was marked seen, so a second
        // ingest finds nothing and the queue stays empty.
        assert_eq!(source.ingest_once(now).await.unwrap(), 0);
        assert!(source.poll().is_none());
    }

    #[tokio::test]
    async fn extracts_cross_device_code_shape() {
        let now = Utc::now();
        let source =
            ImapInboundSource::new(FakeMailbox::new(vec![claude_msg(CLAUDE_CODE_EMAIL, 7)]));
        assert_eq!(source.ingest_once(now).await.unwrap(), 1);

        let store = PendingLinkStore::new();
        store.open(
            "claude-acct",
            vec!["mail.anthropic.com".to_string()],
            None,
            Duration::minutes(10),
            now,
        );
        let email = source.poll().unwrap();
        let resolved = store.consume_matching(&email, now).unwrap();
        assert_eq!(resolved.code.as_deref(), Some("483920"));
    }

    #[tokio::test]
    async fn unauthenticated_message_is_refused_by_the_engine() {
        let now = Utc::now();
        // Reader reports no authenticated domain (DKIM/SPF failed upstream).
        let msg = RawInboundMessage {
            uid: 3,
            raw: CLAUDE_MAGIC_LINK.to_vec(),
            authenticated_domain: None,
        };
        let source = ImapInboundSource::new(FakeMailbox::new(vec![msg]));
        source.ingest_once(now).await.unwrap();

        let store = PendingLinkStore::new();
        store.open(
            "claude-acct",
            vec!["mail.anthropic.com".to_string()],
            None,
            Duration::minutes(10),
            now,
        );
        let email = source.poll().unwrap();
        assert_eq!(email.authenticated_domain, None);
        assert_eq!(
            store.consume_matching(&email, now),
            Err(EmailLinkError::Unauthenticated)
        );
    }
}
