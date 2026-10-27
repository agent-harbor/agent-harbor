// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The SMTP envelope an adapter forwards in request headers, and its routing
//! interpretation.
//!
//! * `X-AH-Envelope-To` — one envelope recipient (RCPT TO,
//!   [RFC 5321 §4.1.1.3](https://www.rfc-editor.org/rfc/rfc5321#section-4.1.1.3))
//!   per header field; repeated for several recipients, at least one, at most
//!   [`MAX_ENVELOPE_RECIPIENTS`]. The recipients are the routing key.
//! * `X-AH-Envelope-From` — the envelope sender (MAIL FROM), at most once;
//!   empty or absent for the null reverse-path. Informational only:
//!   forwarders rewrite it.
//! * `X-AH-Received-At` — when the adapter's provider received the message,
//!   an [RFC 3339](https://www.rfc-editor.org/rfc/rfc3339) timestamp, exactly
//!   once.
//!
//! Values are UTF-8 (SMTPUTF8 addresses are allowed) without control
//! characters; surrounding spaces and tabs are not part of the value.

use axum::http::HeaderMap;
use chrono::{DateTime, Utc};

use ah_credentials::inbound_address::{AddressTemplate, InboundAddressError, ParsedInboundAddress};

/// Header carrying one envelope recipient.
pub const ENVELOPE_TO_HEADER: &str = "x-ah-envelope-to";
/// Header carrying the envelope sender.
pub const ENVELOPE_FROM_HEADER: &str = "x-ah-envelope-from";
/// Header carrying the provider's receipt time.
pub const RECEIVED_AT_HEADER: &str = "x-ah-received-at";
/// Header carrying the request signature.
pub const SIGNATURE_HEADER: &str = "x-ah-signature";

/// The most `X-AH-Envelope-To` fields one request may carry. HTTP servers cap
/// the number of header fields per request (hyper accepts 100), so a message
/// with more recipients is delivered in several requests, each with its own
/// nonce. Email Workers receive one recipient per invocation anyway.
pub const MAX_ENVELOPE_RECIPIENTS: usize = 50;

/// Longest accepted envelope address: the 256-octet RFC 5321 path limit minus
/// the angle brackets ([RFC 5321 §4.5.3.1.3](https://www.rfc-editor.org/rfc/rfc5321#section-4.5.3.1.3)).
pub const MAX_ENVELOPE_ADDRESS_LEN: usize = 254;

/// Longest accepted `X-AH-Received-At` value.
const MAX_RECEIVED_AT_LEN: usize = 64;

/// The envelope headers of one request, as sent (the signed form) and parsed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvelopeHeaders {
    /// `X-AH-Envelope-To` values in the order received.
    pub envelope_to: Vec<String>,
    /// `X-AH-Envelope-From` exactly as sent (the signed form): empty when
    /// absent, and `""` or `<>` for the null reverse-path. See
    /// [`Self::envelope_sender`] for the interpreted value.
    pub envelope_from: String,
    /// `X-AH-Received-At` exactly as sent.
    pub received_at_raw: String,
    /// The parsed receipt time.
    pub received_at: DateTime<Utc>,
}

/// Why the envelope headers are malformed (`400`).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EnvelopeError {
    /// No `X-AH-Envelope-To` field.
    #[error("X-AH-Envelope-To is required")]
    MissingRecipient,
    /// More than [`MAX_ENVELOPE_RECIPIENTS`] recipients.
    #[error("at most {MAX_ENVELOPE_RECIPIENTS} X-AH-Envelope-To fields are accepted")]
    TooManyRecipients,
    /// A recipient that is not a plausible `local@domain` address.
    #[error("X-AH-Envelope-To #{index} is not an address: {reason}")]
    BadRecipient {
        /// 1-based position of the field.
        index: usize,
        /// What is wrong with it.
        reason: &'static str,
    },
    /// A malformed or repeated `X-AH-Envelope-From`.
    #[error("X-AH-Envelope-From is invalid: {0}")]
    BadSender(&'static str),
    /// A missing, repeated or unparseable `X-AH-Received-At`.
    #[error("X-AH-Received-At is invalid: {0}")]
    BadReceivedAt(&'static str),
}

impl EnvelopeHeaders {
    /// Read and validate the envelope headers of a request.
    pub fn from_headers(headers: &HeaderMap) -> Result<Self, EnvelopeError> {
        let mut envelope_to = Vec::new();
        for (index, value) in headers.get_all(ENVELOPE_TO_HEADER).iter().enumerate() {
            if envelope_to.len() == MAX_ENVELOPE_RECIPIENTS {
                return Err(EnvelopeError::TooManyRecipients);
            }
            let index = index + 1;
            let address = header_text(value.as_bytes()).ok_or(EnvelopeError::BadRecipient {
                index,
                reason: "not UTF-8 text without control characters",
            })?;
            validate_address(address)
                .map_err(|reason| EnvelopeError::BadRecipient { index, reason })?;
            envelope_to.push(address.to_string());
        }
        if envelope_to.is_empty() {
            return Err(EnvelopeError::MissingRecipient);
        }

        let mut senders = headers.get_all(ENVELOPE_FROM_HEADER).iter();
        let envelope_from = match (senders.next(), senders.next()) {
            (None, _) => String::new(),
            (Some(_), Some(_)) => return Err(EnvelopeError::BadSender("sent more than once")),
            (Some(value), None) => {
                let text = header_text(value.as_bytes()).ok_or(EnvelopeError::BadSender(
                    "not UTF-8 text without control characters",
                ))?;
                // The null reverse-path may arrive as "" or "<>"; the value is
                // kept as sent because it is part of the signed string.
                if !text.is_empty() && text != "<>" {
                    validate_address(text).map_err(EnvelopeError::BadSender)?;
                }
                text.to_string()
            }
        };

        let mut received = headers.get_all(RECEIVED_AT_HEADER).iter();
        let received_at_raw = match (received.next(), received.next()) {
            (None, _) => return Err(EnvelopeError::BadReceivedAt("missing")),
            (Some(_), Some(_)) => return Err(EnvelopeError::BadReceivedAt("sent more than once")),
            (Some(value), None) => header_text(value.as_bytes())
                .filter(|text| !text.is_empty() && text.len() <= MAX_RECEIVED_AT_LEN)
                .ok_or(EnvelopeError::BadReceivedAt("not an RFC 3339 timestamp"))?,
        };
        let received_at = DateTime::parse_from_rfc3339(received_at_raw)
            .map_err(|_| EnvelopeError::BadReceivedAt("not an RFC 3339 timestamp"))?
            .with_timezone(&Utc);

        Ok(Self {
            envelope_to,
            envelope_from,
            received_at_raw: received_at_raw.to_string(),
            received_at,
        })
    }

    /// The envelope sender, or `None` for the null reverse-path.
    pub fn envelope_sender(&self) -> Option<&str> {
        match self.envelope_from.as_str() {
            "" | "<>" => None,
            sender => Some(sender),
        }
    }
}

/// One envelope recipient with its routing interpretation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvelopeRecipient {
    /// The address exactly as the adapter sent it.
    pub address: String,
    /// How the deployment's address model reads it.
    pub route: RecipientRoute,
}

/// How an envelope recipient maps onto the deployment's inbound address model
/// (`ah_credentials::inbound_address`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecipientRoute {
    /// A well-formed agent mailbox: slug (if the template has one) and purpose.
    Mailbox(ParsedInboundAddress),
    /// On the deployment's mail domain, but not a valid mailbox address
    /// (unknown shape, bad slug, `login` without a token, …).
    Invalid(InboundAddressError),
    /// Not on the deployment's mail domain (or behind another mailbox prefix).
    ForeignDomain,
    /// The deployment has no inbound mailboxes configured.
    Unconfigured,
    /// The source could not name an original recipient: a message in the IMAP
    /// catch-all mailbox without the configured recipient header, or whose
    /// topmost one is not a single address. Never routed anywhere else.
    Missing,
}

impl EnvelopeRecipient {
    /// Interpret `address` under `template`.
    pub fn route(address: &str, template: Option<&AddressTemplate>) -> Self {
        let route = match template {
            None => RecipientRoute::Unconfigured,
            Some(template) => match template.parse(address) {
                Ok(parsed) => RecipientRoute::Mailbox(parsed),
                Err(InboundAddressError::DomainMismatch { .. })
                | Err(InboundAddressError::PrefixMismatch { .. })
                | Err(InboundAddressError::MissingAt) => RecipientRoute::ForeignDomain,
                Err(other) => RecipientRoute::Invalid(other),
            },
        };
        Self {
            address: address.to_string(),
            route,
        }
    }

    /// A recipient the source could not determine ([`RecipientRoute::Missing`]);
    /// it is dropped and audited by purpose dispatch.
    pub fn missing() -> Self {
        Self {
            address: String::new(),
            route: RecipientRoute::Missing,
        }
    }
}

/// Check a recipient a source reported (a relay provider's envelope field) the
/// way `X-AH-Envelope-To` values are checked: a single plausible
/// `local@domain` of at most [`MAX_ENVELOPE_ADDRESS_LEN`] octets without
/// whitespace or control characters.
pub fn check_source_recipient(address: &str) -> Result<(), &'static str> {
    if address.chars().any(char::is_control) {
        return Err("contains control characters");
    }
    validate_address(address)
}

/// The header value as text: valid UTF-8 with no control characters, minus
/// surrounding spaces and tabs.
fn header_text(bytes: &[u8]) -> Option<&str> {
    let text = std::str::from_utf8(bytes).ok()?;
    let text = text.trim_matches(|c| c == ' ' || c == '\t');
    (!text.chars().any(char::is_control)).then_some(text)
}

/// A plausible `local@domain` envelope address (the server never delivers to
/// it, so this checks shape and size, not full RFC 5321 syntax).
fn validate_address(address: &str) -> Result<(), &'static str> {
    if address.len() > MAX_ENVELOPE_ADDRESS_LEN {
        return Err("longer than 254 octets");
    }
    if address.chars().any(char::is_whitespace) {
        return Err("contains whitespace");
    }
    let Some((local, domain)) = address.rsplit_once('@') else {
        return Err("has no @");
    };
    if local.is_empty() || domain.is_empty() {
        return Err("has an empty local part or domain");
    }
    if address.contains(',') || address.contains('<') || address.contains('>') {
        return Err("is a list or a bracketed path, not a single address");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.append(*name, HeaderValue::from_str(value).expect("header value"));
        }
        map
    }

    #[test]
    #[serial_test::parallel(env)]
    fn parses_repeated_recipients_in_order() {
        let parsed = EnvelopeHeaders::from_headers(&headers(&[
            (ENVELOPE_TO_HEADER, " b.manager@mail.example.com "),
            (ENVELOPE_TO_HEADER, "a.manager@mail.example.com"),
            (ENVELOPE_FROM_HEADER, "<>"),
            (RECEIVED_AT_HEADER, "2026-10-15T12:00:00+02:00"),
        ]))
        .expect("parses");
        assert_eq!(
            parsed.envelope_to,
            vec!["b.manager@mail.example.com", "a.manager@mail.example.com"]
        );
        assert_eq!(parsed.envelope_from, "<>", "kept as sent: it is signed");
        assert_eq!(parsed.envelope_sender(), None);
        assert_eq!(parsed.received_at.to_rfc3339(), "2026-10-15T10:00:00+00:00");
        assert_eq!(parsed.received_at_raw, "2026-10-15T12:00:00+02:00");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn refuses_malformed_envelopes() {
        let at = (RECEIVED_AT_HEADER, "2026-10-15T12:00:00Z");
        let to = (ENVELOPE_TO_HEADER, "a@example.com");
        assert_eq!(
            EnvelopeHeaders::from_headers(&headers(&[at])),
            Err(EnvelopeError::MissingRecipient)
        );
        assert!(matches!(
            EnvelopeHeaders::from_headers(&headers(&[(ENVELOPE_TO_HEADER, "a@b, c@d"), at])),
            Err(EnvelopeError::BadRecipient { index: 1, .. })
        ));
        assert!(matches!(
            EnvelopeHeaders::from_headers(&headers(&[to, (ENVELOPE_TO_HEADER, "nobody"), at])),
            Err(EnvelopeError::BadRecipient { index: 2, .. })
        ));
        assert!(matches!(
            EnvelopeHeaders::from_headers(&headers(&[to])),
            Err(EnvelopeError::BadReceivedAt(_))
        ));
        assert!(matches!(
            EnvelopeHeaders::from_headers(&headers(&[to, (RECEIVED_AT_HEADER, "yesterday")])),
            Err(EnvelopeError::BadReceivedAt(_))
        ));
        assert!(matches!(
            EnvelopeHeaders::from_headers(&headers(&[
                to,
                at,
                (ENVELOPE_FROM_HEADER, "a@b"),
                (ENVELOPE_FROM_HEADER, "c@d")
            ])),
            Err(EnvelopeError::BadSender(_))
        ));
        let many: Vec<(&'static str, &str)> =
            std::iter::repeat_n(to, MAX_ENVELOPE_RECIPIENTS + 1).chain([at]).collect();
        assert_eq!(
            EnvelopeHeaders::from_headers(&headers(&many)),
            Err(EnvelopeError::TooManyRecipients)
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn routes_recipients_through_the_address_template() {
        let template = AddressTemplate::for_mail_domain("mail.example.com").expect("template");
        let mailbox = EnvelopeRecipient::route("Alice.Manager@Mail.Example.com", Some(&template));
        assert!(
            matches!(mailbox.route, RecipientRoute::Mailbox(ref p) if p.purpose_name() == "manager")
        );
        assert_eq!(mailbox.address, "Alice.Manager@Mail.Example.com");
        assert!(matches!(
            EnvelopeRecipient::route("alice.login@mail.example.com", Some(&template)).route,
            RecipientRoute::Invalid(_)
        ));
        assert_eq!(
            EnvelopeRecipient::route("alice@gmail.com", Some(&template)).route,
            RecipientRoute::ForeignDomain
        );
        assert_eq!(
            EnvelopeRecipient::route("alice.manager@mail.example.com", None).route,
            RecipientRoute::Unconfigured
        );
    }
}
