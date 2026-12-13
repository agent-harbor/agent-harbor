// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Email adapter for the AH `ConversationalChannel` abstraction.
//!
//! M1 of the Email-Channel initiative: ship the [`EmailApiClient`]
//! trait, the real (`async-imap` + `lettre` + `mail-parser` + `cfdkim`)
//! implementation, MIME parsing, DKIM verification with a custom
//! resolver seam for tests, SPF recording (M3 enforces), and the
//! [`crate::ConversationalChannel`] impl declaring Email's per-axis
//! values:
//!
//! - `channel_type = "email"`
//! - `conversation_unit = BoundedThread` (Message-ID + In-Reply-To +
//!   References define the thread)
//! - `body_format = EmailMultipart` (HTML + plaintext alternative)
//! - `mention_resolution = Addressed` (the bot's address appears in
//!   To: or Cc: — no body scan)
//! - `auth_model = EmailMailbox` (envelope-encrypted IMAP + SMTP
//!   credential pair)
//! - `webhook_signature_scheme = NoWebhook` (M1 is IMAP-pull only;
//!   M3 adds relay-mode HMAC webhooks)
//! - `recommended_inbound_transport = MailboxPoll` (long-lived IMAP
//!   IDLE per install)
//! - `attention_capability = FullReadActOnMention` (every message
//!   in the bot's mailbox is, by mailbox semantics, addressed to it)
//!
//! # Why this adapter has NO `MockEmailApiClient`
//!
//! The framework's mock-first principle ("only the LLM and the
//! external platform are mocked; AH runs for real") is *intentionally
//! relaxed* for email.  MTA protocols (SMTP RFC 5321, IMAP RFC 9051,
//! DKIM RFC 6376, SPF RFC 7208, DMARC RFC 7489) are intricate enough
//! that a faithful mock would lose more than it gains.  Every M1
//! integration test runs against a real Mailpit instance
//! (`MailpitFixture` test-helper in `crates/ah-rest-server/tests/email_fixtures/`).
//!
//! The unit tests in [`tests`] use real `cfdkim` + real `mail-parser`
//! against pre-signed `.eml` fixtures and a stub `cfdkim::dns::Lookup`
//! that returns the fixture's public TXT record.  No `MockEmailApiClient`
//! anywhere.
//!
//! # Mailpit IMAP support
//!
//! Mailpit 1.29.6 (the current ah devshell version) does NOT ship an
//! IMAP listener; only SMTP + HTTP API + POP3.  The shipped
//! [`client::MailpitHttpEmailApiClient`] is the M1 inbound transport
//! the integration tests exercise — it polls Mailpit's `/api/v1/messages`
//! HTTP endpoint instead of opening an IMAP IDLE connection.  The
//! production-shaped [`client::RealEmailApiClient`] uses `async-imap`
//! and is shipped so M3 can swap clients without API churn.

pub mod authentication;
pub mod bounce;
pub mod bound_sender;
pub mod client;
pub mod commands;
pub mod dkim;
pub mod dmarc;
pub mod events;
pub mod imap;
pub mod mime;
pub mod relay;
pub mod smtp;
pub mod spf;

#[cfg(test)]
mod tests;

pub use authentication::{
    DiscoveredDmarcPolicy, DkimCheckOutcome, DkimSignatureCheck, InboundMailAuthenticator,
    MailAuthError, MailAuthVerdict, MailAuthentication, UnauthenticatedReason,
};
pub use bounce::{BounceInfo, BounceKind, parse_bounce, parse_dsn_text};
pub use bound_sender::{
    BoundSenderDkimDecision, BoundSenderDkimPolicy, DKIM_UNSIGNED_OPT_OUT_KEY, DkimOptOutError,
};
pub use client::{
    DkimResult, DkimVerification, EMAIL_CHANNEL_TYPE, EmailApiClient, EmailError, EmailInboxStream,
    InboundMessageUid, MailpitHttpEmailApiClient, OutboundEmail, RawEmail, RealEmailApiClient,
};
pub use commands::{ParsedCommand, parse_command};
pub use dkim::{
    DKIM_VERIFICATION_DEADLINE, DkimDomainOutcome, StaticDkimResolver,
    verify_dkim_detailed_with_resolver, verify_dkim_with_resolver, verify_signatures_for_domain,
};
pub use dmarc::{
    DmarcAction, DmarcAlignment, DmarcLookup, DmarcOverride, DmarcPolicy, DmarcVerdict,
    evaluate_dmarc_verdict, lookup_dmarc_record, parse_dmarc_record, resolve_dmarc_policy,
};
pub use events::{ParsedEmailEvent, parse_email_event};
pub use mime::ParsedEmail;
pub use relay::{
    MailgunReplayCache, MailgunReplayScope, MailgunVerifier, PostmarkAuth, PostmarkCredentials,
    RelayConfigError, RelayCredentials, RelayParseError, RelayProvider, RelaySigningSecret,
    ScopedMailgunReplayCache, SendgridVerifier, parse_mailgun_form, parse_postmark_json,
    parse_sendgrid_form, parsed_into_raw_email,
};
pub use spf::{SpfRecord, SpfResult};
