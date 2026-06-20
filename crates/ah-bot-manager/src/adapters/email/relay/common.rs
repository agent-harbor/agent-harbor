// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Common types for the relay-mode webhook parsers.

use crate::adapters::email::client::RawEmail;

/// Identifier for which relay provider an install uses.  Mirrors the
/// `install_metadata.relay_provider` field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelayProvider {
    /// SendGrid Inbound Parse webhook.
    Sendgrid,
    /// Mailgun Routes webhook.
    Mailgun,
    /// Postmark Inbound Parse webhook.
    Postmark,
}

impl RelayProvider {
    /// Parse the `install_metadata.relay_provider` field.
    pub fn parse(s: &str) -> Option<RelayProvider> {
        match s.trim().to_ascii_lowercase().as_str() {
            "sendgrid" => Some(RelayProvider::Sendgrid),
            "mailgun" => Some(RelayProvider::Mailgun),
            "postmark" => Some(RelayProvider::Postmark),
            _ => None,
        }
    }
}

/// Errors returned by the relay parsers + signature verifiers.
#[derive(Debug, Clone, thiserror::Error)]
pub enum RelayParseError {
    /// Signature header / payload mismatch.
    #[error("signature verification failed: {0}")]
    SignatureFailed(String),
    /// Required field missing or malformed.
    #[error("malformed payload: {0}")]
    MalformedPayload(String),
    /// Unknown / unsupported provider.
    #[error("unknown provider: {0}")]
    UnknownProvider(String),
}

/// Build a [`RawEmail`] from the relay-extracted MIME bytes.  The
/// `uid` field is synthetic — relays don't carry a UID, so the
/// caller passes a stable monotonic id (or 0 when none is needed).
pub fn parsed_into_raw_email(uid: u32, raw_mime: Vec<u8>) -> RawEmail {
    RawEmail { uid, raw: raw_mime }
}

/// Validate a header-value field from a relay-provider webhook
/// fallback payload (`from`, `to`, `subject`, `message_id`).
///
/// The fallback branch in each relay parser reconstructs an RFC 5322
/// envelope by interpolating these fields into a `"Header: {value}\r\n"`
/// template. RFC 5322 §2.2 forbids CR/LF in header values; the relay
/// providers normalize legitimate email so a CR/LF here is always
/// either an upstream bug or an injection attempt by the original
/// (unauthenticated) message sender. Reject the request rather than
/// build a MIME blob that downstream parsers would treat as carrying
/// attacker-supplied extra headers (e.g. `Bcc:`, `Reply-To:`, or a
/// re-stated `Content-Type:` redirecting the parse).
pub fn validate_header_value(field: &str, value: &str) -> Result<(), RelayParseError> {
    if value.bytes().any(|b| b == b'\r' || b == b'\n' || b == b'\0') {
        return Err(RelayParseError::MalformedPayload(format!(
            "header field `{field}` contains illegal CR/LF/NUL"
        )));
    }
    Ok(())
}
