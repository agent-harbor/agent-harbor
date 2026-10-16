// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Postmark Inbound webhook parser + auth verifier.
//!
//! Postmark posts inbound emails as `application/json`.  The payload
//! shape (abridged):
//!   - `From`, `To`, `Subject`, `MessageID`, `TextBody`, `HtmlBody`.
//!   - `RawEmail` — the full RFC 5322 blob (only present when the
//!     "Include raw email content" toggle is enabled on the server's
//!     Inbound stream).
//!   - `Headers` — array of `{ Name, Value }` pairs.
//!
//! Auth: HTTP Basic Auth, with the credentials configured in the
//! Postmark account.  The `Authorization: Basic <base64(user:pass)>`
//! header is required.

use base64::Engine;

use super::common::{
    RelayDelivery, RelayParseError, parsed_into_raw_email, split_recipients, validate_header_value,
};
use crate::adapters::email::client::RawEmail;

/// Auth verifier for Postmark Inbound webhooks.
pub struct PostmarkAuth;

impl PostmarkAuth {
    /// Verify the `Authorization` header.
    ///
    /// `auth_header` is the value of the `Authorization` request
    /// header (the `"Basic <base64>"` form).  `expected_user` +
    /// `expected_pass` are the credentials configured in Postmark.
    pub fn verify(
        auth_header: &str,
        expected_user: &str,
        expected_pass: &str,
    ) -> Result<(), RelayParseError> {
        let trimmed = auth_header.trim();
        let rest = trimmed.strip_prefix("Basic ").or_else(|| trimmed.strip_prefix("basic "));
        let encoded = match rest {
            Some(r) => r,
            None => {
                return Err(RelayParseError::SignatureFailed(
                    "missing or non-Basic Authorization header".to_string(),
                ));
            }
        };
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(encoded.trim())
            .map_err(|e| RelayParseError::SignatureFailed(format!("base64 decode: {e}")))?;
        let s = std::str::from_utf8(&decoded)
            .map_err(|e| RelayParseError::SignatureFailed(format!("utf-8 decode: {e}")))?;
        let (user, pass) = match s.split_once(':') {
            Some(p) => p,
            None => {
                return Err(RelayParseError::SignatureFailed(
                    "Basic auth missing colon separator".to_string(),
                ));
            }
        };
        if !constant_time_eq(user.as_bytes(), expected_user.as_bytes())
            || !constant_time_eq(pass.as_bytes(), expected_pass.as_bytes())
        {
            return Err(RelayParseError::SignatureFailed(
                "Basic auth credentials mismatch".to_string(),
            ));
        }
        Ok(())
    }
}

/// Parse a Postmark Inbound webhook JSON payload.  Prefers the
/// `RawEmail` field; falls back to reconstructing a minimal RFC 5322
/// message from the parsed fields.
pub fn parse_postmark_json(value: &serde_json::Value) -> Result<RawEmail, RelayParseError> {
    if let Some(raw) = value.get("RawEmail").and_then(|v| v.as_str()) {
        if !raw.is_empty() {
            return Ok(parsed_into_raw_email(0, raw.as_bytes().to_vec()));
        }
    }
    let from = value.get("From").and_then(|v| v.as_str()).unwrap_or("");
    let to = value.get("To").and_then(|v| v.as_str()).unwrap_or("");
    let subject = value.get("Subject").and_then(|v| v.as_str()).unwrap_or("");
    let text = value.get("TextBody").and_then(|v| v.as_str()).unwrap_or("");
    let message_id = value.get("MessageID").and_then(|v| v.as_str()).unwrap_or("");
    if from.is_empty() || to.is_empty() {
        return Err(RelayParseError::MalformedPayload(
            "missing `RawEmail` and missing From/To fallback fields".to_string(),
        ));
    }
    validate_header_value("From", from)?;
    validate_header_value("To", to)?;
    validate_header_value("Subject", subject)?;
    validate_header_value("MessageID", message_id)?;
    let msg_id_header = if message_id.is_empty() {
        String::new()
    } else {
        format!("Message-ID: <{message_id}>\r\n")
    };
    let raw =
        format!("From: {from}\r\nTo: {to}\r\nSubject: {subject}\r\n{msg_id_header}\r\n{text}\r\n");
    Ok(parsed_into_raw_email(0, raw.into_bytes()))
}

/// The Postmark inbound-stream setting that adds the raw message to the
/// webhook JSON as `RawEmail` (<https://postmarkapp.com/developer/webhooks/inbound-webhook>).
pub const POSTMARK_RAW_MIME_SETTING: &str =
    "enable \"Include raw email content in JSON payload\" on the Postmark inbound stream";

/// The agent-mailbox delivery in a Postmark inbound webhook: the raw message
/// (`RawEmail`, present only with [`POSTMARK_RAW_MIME_SETTING`]) and the
/// envelope recipient Postmark received it for (`OriginalRecipient`). Postmark
/// reports no envelope sender. Basic auth is verified separately
/// ([`PostmarkAuth`]).
pub fn postmark_delivery(value: &serde_json::Value) -> Result<RelayDelivery, RelayParseError> {
    let raw_mime = value
        .get("RawEmail")
        .and_then(|v| v.as_str())
        .filter(|raw| !raw.is_empty())
        .ok_or(RelayParseError::RawMimeMissing(POSTMARK_RAW_MIME_SETTING))?
        .as_bytes()
        .to_vec();
    let recipient = value.get("OriginalRecipient").and_then(|v| v.as_str()).ok_or_else(|| {
        RelayParseError::EnvelopeMissing("no `OriginalRecipient` field".to_string())
    })?;
    Ok(RelayDelivery {
        raw_mime,
        envelope_to: split_recipients("OriginalRecipient", recipient)?,
        envelope_from: None,
    })
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut acc = 0u8;
    for i in 0..a.len() {
        acc |= a[i] ^ b[i];
    }
    acc == 0
}

#[cfg(test)]
mod tests_unit {
    use super::*;

    #[test]
    fn postmark_auth_round_trip() {
        let user = "ah-user";
        let pass = "ah-pass";
        let encoded = base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pass}"));
        let header = format!("Basic {encoded}");
        assert!(PostmarkAuth::verify(&header, user, pass).is_ok());
        assert!(PostmarkAuth::verify(&header, user, "wrong").is_err());
        assert!(PostmarkAuth::verify("Bearer x", user, pass).is_err());
    }

    #[test]
    fn postmark_parse_raw_email_field() {
        let payload = serde_json::json!({ "RawEmail": "From: a\r\n\r\nbody" });
        let raw = parse_postmark_json(&payload).expect("parse");
        assert!(raw.raw.starts_with(b"From: a"));
    }

    #[test]
    fn postmark_parse_fallback() {
        let payload = serde_json::json!({
            "From": "alice@x.com",
            "To": "bot@y.com",
            "Subject": "hi",
            "TextBody": "body",
        });
        let raw = parse_postmark_json(&payload).expect("parse");
        let s = std::str::from_utf8(&raw.raw).unwrap();
        assert!(s.contains("From: alice@x.com"));
    }

    #[test]
    fn postmark_parse_rejects_missing_fields() {
        let payload = serde_json::json!({});
        assert!(parse_postmark_json(&payload).is_err());
    }

    /// Header-injection regression: a malicious sender supplying a
    /// `Subject` containing `\r\nBcc: ...` (encoded as JSON-escaped
    /// CRLF) must NOT produce a MIME blob carrying the injected `Bcc:`
    /// header. The original email sender is unauthenticated, so this
    /// is exploitable via any inbound message routed through Postmark.
    #[test]
    fn postmark_parse_rejects_subject_header_injection() {
        let payload = serde_json::json!({
            "From": "alice@x.com",
            "To": "bot@y.com",
            "Subject": "hi\r\nBcc: attacker@evil.com",
            "TextBody": "body",
        });
        let err = parse_postmark_json(&payload).expect_err("must reject CRLF in subject");
        match err {
            RelayParseError::MalformedPayload(msg) => {
                assert!(msg.contains("Subject"));
            }
            other => panic!("expected MalformedPayload, got {other:?}"),
        }
    }

    #[test]
    fn postmark_delivery_requires_raw_email_and_original_recipient() {
        let payload = serde_json::json!({
            "From": "alice@x.com",
            "To": "alice@gmail.com",
            "OriginalRecipient": "a.manager@ah.example.com",
            "TextBody": "body",
        });
        assert!(matches!(
            postmark_delivery(&payload),
            Err(RelayParseError::RawMimeMissing(_))
        ));
        let payload = serde_json::json!({
            "RawEmail": "From: a\r\n\r\nbody",
            "To": "alice@gmail.com",
            "OriginalRecipient": "a.manager@ah.example.com",
        });
        let delivery = postmark_delivery(&payload).expect("delivery");
        assert_eq!(delivery.envelope_to, vec!["a.manager@ah.example.com"]);
        let payload = serde_json::json!({ "RawEmail": "From: a\r\n\r\nbody", "To": "x@y" });
        assert!(
            matches!(
                postmark_delivery(&payload),
                Err(RelayParseError::EnvelopeMissing(_))
            ),
            "To: is never the routing key"
        );
    }

    /// Header-injection regression for the `MessageID` field.
    #[test]
    fn postmark_parse_rejects_message_id_header_injection() {
        let payload = serde_json::json!({
            "From": "alice@x.com",
            "To": "bot@y.com",
            "Subject": "hi",
            "MessageID": "abc\r\nReply-To: attacker@evil.com",
            "TextBody": "body",
        });
        assert!(parse_postmark_json(&payload).is_err());
    }
}
