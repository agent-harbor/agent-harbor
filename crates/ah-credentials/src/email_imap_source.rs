// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The provider-neutral half of the IMAP inbound source
//! (`specs/Communication-Channels.md` §"Inbound email: agent mailboxes",
//! "IMAP source"; Inbound Email M8).
//!
//! A self-hosted deployment can receive its agent mailboxes through one
//! **dedicated catch-all mailbox** on its mail domain that the server polls
//! over IMAP. Every message fetched from it goes through the same path as a
//! message posted to the inbound message API: Agent Harbor verifies DKIM and
//! DMARC alignment itself, routes the message by its envelope recipient
//! through the address model, and hands it to purpose dispatch (login mail
//! into the database-backed login mailboxes, named purposes into the Email
//! Channel). This module holds the parts that need no IMAP client and no
//! server:
//!
//! * [`RawMailboxReader`] / [`RawMailboxSession`] — the mailbox seam: open one
//!   session per poll, fetch the unseen raw messages, mark each one seen. The
//!   IMAP implementation lives with the async IMAP client in `ah-bot-manager`,
//!   wired by the server (`ah_rest_server::inbound_email::imap`).
//! * [`original_recipient`] — the routing key of a message in the catch-all
//!   mailbox (below).
//! * [`parse_inbound_email`] — the `InboundEmail` shape the login correlation
//!   engine consumes, extracted from an authenticated raw message.
//!
//! ## The original recipient of a catch-all message
//!
//! IMAP has no envelope: a message in a mailbox carries only its header
//! section. A catch-all mailbox receives mail for every address of the domain,
//! so the address a message was delivered *to* must come from a trace header
//! that the receiving provider's final delivery agent stamps when it files the
//! message — `Delivered-To:` (RFC 9228; Gmail, Google Workspace, most local
//! delivery agents), `X-Original-To:` (Postfix, the recipient before alias or
//! catch-all rewriting), `Envelope-To:` (Exim) or `X-Forwarded-To:`. The
//! deployment configures which one its provider stamps
//! (`inbound-email.imap.recipient-header`, default `Delivered-To`).
//!
//! The rule is precise because these headers are also something a sender can
//! write: anyone can put `Delivered-To: alice.manager@…` into a message they
//! send. Trace headers are *prepended* (RFC 5321 §4.4, RFC 9228 §4), so the
//! field the final delivery agent added is the **topmost** one, above anything
//! the sender or an intermediate forwarder wrote. Therefore:
//!
//! 1. only the **topmost** occurrence of the configured header is read; a
//!    deeper one is never used, whatever it says;
//! 2. there is **no fallback** to another header name: a header the provider
//!    does not stamp is entirely sender-controlled, so falling back to it would
//!    let a sender choose the route whenever the configured one is absent;
//! 3. `To:` and `Cc:` are **never** read — they name the user's own address on
//!    forwarded mail, and are freely forgeable;
//! 4. a message without the header, or whose topmost field is not exactly one
//!    address, has no original recipient and is dropped (audited) by the
//!    caller.
//!
//! This is safe only on a **dedicated** catch-all mailbox whose provider stamps
//! the configured header on every delivery. On a shared or personal mailbox,
//! mail that reached it any other way (a direct send to the mailbox, a
//! forward by a filter the provider does not stamp) would carry only
//! sender-written headers. The routed address must still be a mailbox of the
//! deployment's address template (the caller routes it), and every purpose
//! still requires a DKIM-authenticated sender, so a forged recipient header can
//! at most address mail to a mailbox the sender could have mailed directly.
//!
//! ## History
//!
//! Before Inbound Email M8 this module buffered parsed messages in memory for
//! an in-process `PendingLinkStore` correlation (`ImapInboundSource`), with
//! the reader supplying its own DKIM verdict. IMAP login mail now goes through
//! the shared verifier and the database-backed
//! [`crate::login_mailboxes::LoginMailboxes`] like every other source, so that
//! buffer is gone.

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use ah_config_types::inbound_email::ImapRecipientHeader;

use crate::email_link::InboundEmail;

/// A raw message pulled off the mailbox by a [`RawMailboxReader`].
///
/// `Debug` prints the size only: the message can carry a one-time login link.
#[derive(Clone, PartialEq, Eq)]
pub struct RawInboundMessage {
    /// Mailbox-side id (IMAP UID), used to mark the message seen.
    pub uid: u32,
    /// The full RFC 5322 message, byte-for-byte as stored.
    pub raw: Vec<u8>,
}

impl std::fmt::Debug for RawInboundMessage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RawInboundMessage")
            .field("uid", &self.uid)
            .field("raw_len", &self.raw.len())
            .finish()
    }
}

/// A mailbox read failure surfaced by a [`RawMailboxReader`].
#[derive(Debug, thiserror::Error)]
pub enum MailboxError {
    /// The underlying transport (connection, login, protocol) failed. The text
    /// never carries the password or message content.
    #[error("mailbox transport error: {0}")]
    Transport(String),
}

/// The raw-mailbox read seam. In production an IMAP-backed reader (TLS by
/// default) logs in once per poll and runs `UID SEARCH UNSEEN` +
/// `UID FETCH BODY.PEEK[]` and `UID STORE +FLAGS (\Seen)` on that one session;
/// tests substitute a fake IMAP server.
#[async_trait]
pub trait RawMailboxReader: Send + Sync {
    /// Open one authenticated session (one connection, one login) for a poll
    /// cycle. Fetching and marking messages seen both go through it, because
    /// mail providers throttle or lock out an account that logs in repeatedly.
    async fn open(&self) -> Result<Box<dyn RawMailboxSession>, MailboxError>;
}

/// One authenticated mailbox session, opened by [`RawMailboxReader::open`] for
/// a single poll cycle. Messages are identified by UID throughout, which stays
/// stable while the session marks others seen (sequence numbers do not survive
/// an expunge by another client).
///
/// A session is never reconnected: after any error the caller stops using it
/// and ends the cycle, so messages it has not marked stay unseen for the next
/// poll, which opens a fresh session.
#[async_trait]
pub trait RawMailboxSession: Send {
    /// Fetch the currently unseen raw messages, oldest first, without marking
    /// them seen.
    async fn fetch_unseen(&mut self) -> Result<Vec<RawInboundMessage>, MailboxError>;

    /// Mark a message consumed (IMAP `\Seen`) so a later poll does not deliver
    /// it again. Idempotent.
    async fn mark_seen(&mut self, uid: u32) -> Result<(), MailboxError>;

    /// End the session (IMAP `LOGOUT`), best effort: the cycle's outcome is
    /// already decided, so a failure here is not reported.
    async fn close(self: Box<Self>);
}

/// The original envelope recipient of a message in a catch-all mailbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OriginalRecipient {
    /// The topmost `header` field holds exactly this one address (trimmed,
    /// angle brackets removed; not yet routed through the address model).
    Address(String),
    /// The message has no `header` field.
    Missing,
    /// The topmost `header` field is not exactly one address (empty, a list, a
    /// group, junk). Deeper fields are not consulted.
    Malformed,
}

/// The original envelope recipient of `raw` per the configured `header`: the
/// value of its **topmost** occurrence only (module documentation). Never reads
/// `To:` or `Cc:`.
pub fn original_recipient(raw: &[u8], header: ImapRecipientHeader) -> OriginalRecipient {
    let name = header.field_name();
    let Some(value) = header_fields(raw).find_map(|(field, value)| {
        field.trim_end_matches([' ', '\t']).eq_ignore_ascii_case(name).then_some(value)
    }) else {
        return OriginalRecipient::Missing;
    };
    single_address(&value).map_or(OriginalRecipient::Malformed, OriginalRecipient::Address)
}

/// The header fields of `raw` in order, top to bottom, unfolded
/// (RFC 5322 §2.2.3), as `(name, value)`. Stops at the empty line that ends the
/// header section; lines that are neither fields nor continuations end it too,
/// as a parser would treat them as the body.
fn header_fields(raw: &[u8]) -> impl Iterator<Item = (String, String)> + '_ {
    let mut lines = raw
        .split(|&b| b == b'\n')
        .map(|line| line.strip_suffix(b"\r").unwrap_or(line))
        .peekable();
    std::iter::from_fn(move || {
        let line = lines.next()?;
        if line.is_empty() {
            return None;
        }
        let text = String::from_utf8_lossy(line);
        let (name, first) = text.split_once(':')?;
        if name.is_empty() || name.starts_with([' ', '\t']) {
            return None;
        }
        let mut value = first.to_string();
        while let Some(next) = lines.peek() {
            if next.starts_with(b" ") || next.starts_with(b"\t") {
                value.push_str(&String::from_utf8_lossy(next));
                lines.next();
            } else {
                break;
            }
        }
        Some((name.to_string(), value))
    })
}

/// The one address in a trace-header value: `local@domain`, `<local@domain>`
/// or `Name <local@domain>`, or `None` for anything else (a list, a group, an
/// empty value, whitespace or control characters inside the address).
fn single_address(value: &str) -> Option<String> {
    let value = value.trim();
    let address = match (value.find('<'), value.rfind('>')) {
        (Some(open), Some(close)) if open < close && close == value.len() - 1 => {
            &value[open + 1..close]
        }
        (None, None) => value,
        _ => return None,
    };
    let address = address.trim();
    let well_formed = !address.is_empty()
        && address.matches('@').count() == 1
        && !address.starts_with('@')
        && !address.ends_with('@')
        && !address.chars().any(|c| {
            c.is_whitespace() || c.is_control() || matches!(c, ',' | ';' | '<' | '>' | '"')
        });
    well_formed.then(|| address.to_string())
}

/// Parse a raw RFC 5322 blob into the [`InboundEmail`] shape the correlation
/// engine consumes.
///
/// Extracts the `From:` address, the `Subject:`, and a body. The body is the
/// `text/plain` part when present (where magic-link / code emails keep the
/// clean, un-obfuscated link); it falls back to the `text/html` part otherwise.
/// `authenticated_domain` is passed through from the caller's sender
/// verification verbatim — this function never derives it from headers.
/// Returns `None` only when `mail-parser` rejects the blob entirely.
pub fn parse_inbound_email(
    raw: &[u8],
    authenticated_domain: Option<String>,
    received_at: DateTime<Utc>,
) -> Option<InboundEmail> {
    let message = mail_parser::MessageParser::default().parse(raw)?;

    let from = message.from().and_then(first_address).unwrap_or_default();

    let subject = message.subject().map(str::to_string).unwrap_or_default();

    // Prefer a real text/plain body; fall back to text/html. Magic-link emails
    // that have a text part keep the usable link there. `body_text` is not
    // used for this: on an HTML-only message (Claude's sign-in mail) it
    // returns `mail-parser`'s text rendering of the HTML, which drops every
    // `href`, the link included.
    let plain = message
        .text_body
        .first()
        .and_then(|&id| message.part(id))
        .and_then(|part| match &part.body {
            mail_parser::PartType::Text(text) => Some(text.to_string()),
            _ => None,
        })
        .filter(|s| !s.trim().is_empty());
    let body = plain
        .or_else(|| message.body_html(0).map(|s| s.to_string()))
        .unwrap_or_default();

    // `To:` counts only when the authenticating signature covers it: an
    // unsigned `To:` is whatever a forwarder or attacker wrote.
    let recipients = match authenticated_domain.as_deref() {
        Some(domain) if dkim_covers_field(raw, domain, "to") => {
            message.to().map(all_addresses).unwrap_or_default()
        }
        _ => Vec::new(),
    };

    Some(InboundEmail {
        authenticated_domain,
        from,
        subject,
        body,
        received_at,
        recipients,
    })
}

/// Whether the `DKIM-Signature`s of `raw` aligned with `domain` (their `d=`
/// equals it or is a parent of it, as the verifier aligns,
/// `ah-bot-manager`'s `authentication` module) all list `field` in their
/// signed header fields (`h=`, RFC 6376 §3.5), and there is at least one.
/// Requiring every aligned signature, not just one, means a signature added
/// beside the one that verified cannot vouch for a header the verified one
/// left unsigned.
pub fn dkim_covers_field(raw: &[u8], domain: &str, field: &str) -> bool {
    let domain = domain.trim_end_matches('.').to_ascii_lowercase();
    let mut aligned = 0usize;
    for signature in header_values(raw, "dkim-signature") {
        let tags = dkim_tags(&signature);
        let Some(signer) = tags.iter().find(|(k, _)| k == "d").map(|(_, v)| v.to_ascii_lowercase())
        else {
            continue;
        };
        let signer = signer.trim_end_matches('.');
        let is_aligned = domain == signer
            || (domain.ends_with(&format!(".{signer}")) && signer.split('.').count() >= 2);
        if !is_aligned {
            continue;
        }
        aligned += 1;
        let covers = tags
            .iter()
            .find(|(k, _)| k == "h")
            .is_some_and(|(_, h)| h.split(':').any(|name| name.trim().eq_ignore_ascii_case(field)));
        if !covers {
            return false;
        }
    }
    aligned > 0
}

/// The unfolded values of every `name` field of `raw`'s header section.
fn header_values(raw: &[u8], name: &str) -> Vec<String> {
    let text = String::from_utf8_lossy(raw);
    let mut values: Vec<String> = Vec::new();
    let mut current: Option<String> = None;
    for line in text.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.is_empty() {
            break; // the end of the header section
        }
        if line.starts_with([' ', '\t']) {
            if let Some(value) = current.as_mut() {
                value.push(' ');
                value.push_str(line.trim());
            }
            continue;
        }
        if let Some(done) = current.take() {
            values.push(done);
        }
        if let Some((field, value)) = line.split_once(':') {
            if field.trim().eq_ignore_ascii_case(name) {
                current = Some(value.trim().to_string());
            }
        }
    }
    values.extend(current);
    values
}

/// The `tag=value` pairs of a DKIM tag list (RFC 6376 §3.2), with folding
/// whitespace removed from the values.
fn dkim_tags(value: &str) -> Vec<(String, String)> {
    value
        .split(';')
        .filter_map(|pair| {
            let (tag, value) = pair.split_once('=')?;
            let value: String = value.chars().filter(|c| !c.is_whitespace()).collect();
            Some((tag.trim().to_ascii_lowercase(), value))
        })
        .collect()
}

/// Every address of a parsed address field, lowercase.
fn all_addresses(addr: &mail_parser::Address<'_>) -> Vec<String> {
    let list: Vec<&mail_parser::Addr<'_>> = match addr {
        mail_parser::Address::List(list) => list.iter().collect(),
        mail_parser::Address::Group(groups) => {
            groups.iter().flat_map(|g| g.addresses.iter()).collect()
        }
    };
    list.into_iter()
        .filter_map(|a| a.address.as_deref())
        .map(|a| a.trim().to_ascii_lowercase())
        .collect()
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
            "body carries the one-time link"
        );
        assert_eq!(email.received_at, now);
    }

    /// The topmost occurrence wins; deeper (sender-written) ones, `To:` and
    /// other header names are never consulted.
    #[test]
    fn only_the_topmost_configured_header_names_the_recipient() {
        let raw = b"Delivered-To: alice.manager@ah.example.com\r\n\
X-Original-To: bob.manager@ah.example.com\r\n\
Received: from mx by mailstore\r\n\
Delivered-To: alice.login-0123456789abcdefghijklmnoo@ah.example.com\r\n\
To: alice@gmail.com\r\n\
Subject: hi\r\n\
\r\n\
Delivered-To: in-the-body@ah.example.com\r\n";
        assert_eq!(
            original_recipient(raw, ImapRecipientHeader::DeliveredTo),
            OriginalRecipient::Address("alice.manager@ah.example.com".to_string())
        );
        assert_eq!(
            original_recipient(raw, ImapRecipientHeader::XOriginalTo),
            OriginalRecipient::Address("bob.manager@ah.example.com".to_string())
        );
        // No Envelope-To field in the header section: missing, with no
        // fallback to Delivered-To or To:, and the body is not headers.
        assert_eq!(
            original_recipient(raw, ImapRecipientHeader::EnvelopeTo),
            OriginalRecipient::Missing
        );
    }

    #[test]
    fn recipient_header_forms() {
        let check = |field: &str| {
            let raw = format!("{field}\r\nFrom: a@b.example\r\n\r\nbody\r\n");
            original_recipient(raw.as_bytes(), ImapRecipientHeader::DeliveredTo)
        };
        let alice = OriginalRecipient::Address("alice.manager@ah.example.com".to_string());
        assert_eq!(check("Delivered-To: alice.manager@ah.example.com"), alice);
        assert_eq!(check("delivered-to:<alice.manager@ah.example.com>"), alice);
        assert_eq!(
            check("DELIVERED-TO: Alice <alice.manager@ah.example.com>"),
            alice
        );
        // Folded onto a continuation line (RFC 5322 §2.2.3).
        assert_eq!(
            check("Delivered-To:\r\n <alice.manager@ah.example.com>"),
            alice
        );
        for malformed in [
            "Delivered-To:",
            "Delivered-To: a@x.example, b@x.example",
            "Delivered-To: not-an-address",
            "Delivered-To: <a@x.example> trailing",
            "Delivered-To: a b@x.example",
            "Delivered-To: undisclosed:;",
        ] {
            assert_eq!(
                check(malformed),
                OriginalRecipient::Malformed,
                "{malformed}"
            );
        }
        assert_eq!(
            original_recipient(
                b"\r\nDelivered-To: a@x.example\r\n",
                ImapRecipientHeader::DeliveredTo
            ),
            OriginalRecipient::Missing,
            "a field after the end of the header section is body"
        );
    }
}
