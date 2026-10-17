// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Email-Channel M3: relay-mode inbound transports.
//!
//! Some tenants' firewalls block outbound IMAP.  For those, the
//! adapter accepts inbound email via SendGrid / Mailgun / Postmark
//! Inbound Parse webhooks instead of an IMAP IDLE long-poll.  The
//! downstream pipeline (DKIM verify → DMARC → command parsing →
//! agent invocation) is identical to the IMAP-pull path; only the
//! transport differs.
//!
//! ## Provider matrix
//!
//! | Provider | Body format         | Signature scheme               |
//! |----------|---------------------|--------------------------------|
//! | SendGrid | multipart/form-data | `X-Webhook-Signature` (ECDSA)  |
//! | Mailgun  | multipart/form-data | HMAC-SHA256 over `timestamp + token` |
//! | Postmark | application/json    | HTTP Basic Auth                |
//!
//! All three providers ship the raw MIME blob inside their payload
//! (SendGrid as the `email` part, Mailgun as `body-mime`, Postmark as
//! `RawEmail`).  The relay parsers extract this blob; downstream
//! the bytes feed [`super::events::parse_email_event`] exactly as the
//! IMAP path does.
//!
//! These per-install webhooks serve an Email Channel install's own bot
//! mailbox. Agent mailboxes of the deployment's mail domain are fed by the
//! deployment-level relay endpoints of the inbound path instead
//! (`ah_rest_server::inbound_email::relay`), which reuse the Mailgun and
//! Postmark verifiers here (SendGrid's native ECDSA signature is verified
//! there), require the raw message ([`RelayDelivery`], built by
//! [`mailgun_delivery`], [`sendgrid_delivery`] and [`postmark_delivery`]) and
//! take the routing key from the provider's envelope fields.
//!
//! Each provider lives in its own submodule.

pub mod common;
pub mod mailgun;
pub mod postmark;
pub mod sendgrid;

pub use common::{
    RelayDelivery, RelayParseError, RelayProvider, parse_form_body, parse_multipart_form,
    parse_urlencoded_form, parsed_into_raw_email,
};
pub use mailgun::{MailgunVerifier, mailgun_delivery, parse_mailgun_form};
pub use postmark::{PostmarkAuth, parse_postmark_json, postmark_delivery};
pub use sendgrid::{SendgridVerifier, parse_sendgrid_form, sendgrid_delivery};
