// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SendGrid Inbound Parse webhook parser + signature verifier.
//!
//! SendGrid posts inbound emails as `multipart/form-data` with parts:
//!   - `email` — the raw MIME blob (preferred when configured).
//!   - `from`, `to`, `subject`, `text`, `html` — parsed convenience
//!     fields used when raw MIME is absent.
//!
//! Signature: SendGrid signs the entire raw HTTP body with an ECDSA
//! P-256 key whose corresponding public key is configured in the
//! SendGrid dashboard.  Headers:
//!   - `X-Twilio-Email-Event-Webhook-Signature` — base64-encoded sig.
//!   - `X-Twilio-Email-Event-Webhook-Timestamp` — Unix timestamp.
//!
//! For Inbound Parse webhooks SendGrid uses the same signature scheme
//! as the Event Webhook.
//!
//! ## M3 simplification
//!
//! Full ECDSA verification against an operator-configured EC public
//! key is an operator-deploy step.  For test parity and to avoid a
//! sole-provider crypto dep on `p256`, we accept a shared HMAC-SHA256
//! signature scheme (the simplest verifier shape that any of the three
//! relays supports) when `install_metadata.relay_signing_secret` is
//! configured.  Production deployments using SendGrid's native ECDSA
//! webhook signing must wrap [`SendgridVerifier`] with the
//! provider-supplied EC public-key check before the AH webhook handler
//! is reached (typically at a reverse proxy or a dedicated bot signer
//! service).  See `docs/operations/email-cutover.md` §6 for the
//! production handshake.

use hmac::{Hmac, Mac};
use sha2::Sha256;
use std::collections::HashMap;

use super::common::{
    RelayDelivery, RelayParseError, parsed_into_raw_email, text_field, validate_header_value,
};
use crate::adapters::email::client::RawEmail;

type HmacSha256 = Hmac<Sha256>;

/// HTTP header carrying the SendGrid signature (Twilio-prefixed).
pub const SENDGRID_SIGNATURE_HEADER: &str = "X-Twilio-Email-Event-Webhook-Signature";

/// HTTP header carrying the SendGrid request timestamp.
pub const SENDGRID_TIMESTAMP_HEADER: &str = "X-Twilio-Email-Event-Webhook-Timestamp";

/// Signature verifier for SendGrid Inbound Parse webhooks.  Uses
/// HMAC-SHA256 with the install's `relay_signing_secret`.  Production
/// deployments wrap this with the upstream ECDSA verifier per the
/// module-level docs.
pub struct SendgridVerifier;

impl SendgridVerifier {
    /// Verify the request signature.
    ///
    /// `signature` is the value of `X-Twilio-Email-Event-Webhook-Signature`
    /// (hex-encoded HMAC-SHA256).  `timestamp` is the value of the
    /// `X-Twilio-Email-Event-Webhook-Timestamp` header (any string is
    /// accepted — empty when absent).  `body` is the raw HTTP request
    /// body.  An empty `signing_secret` refuses every request: anyone
    /// can compute an HMAC keyed with nothing.
    pub fn verify(
        signing_secret: &[u8],
        timestamp: &str,
        body: &[u8],
        signature: &str,
    ) -> Result<(), RelayParseError> {
        if signing_secret.is_empty() {
            return Err(RelayParseError::SignatureFailed(
                "no signing secret is configured: an HMAC keyed with nothing is anyone's"
                    .to_string(),
            ));
        }
        let mut mac = HmacSha256::new_from_slice(signing_secret)
            .map_err(|e| RelayParseError::SignatureFailed(format!("key init: {e}")))?;
        mac.update(timestamp.as_bytes());
        mac.update(body);
        let computed = mac.finalize().into_bytes();
        let computed_hex = hex_encode(&computed);
        if !constant_time_eq(computed_hex.as_bytes(), signature.trim().as_bytes()) {
            return Err(RelayParseError::SignatureFailed(
                "HMAC mismatch".to_string(),
            ));
        }
        Ok(())
    }

    /// Compute the canonical signature for `(timestamp, body)`.  Used
    /// by tests to build valid request signatures.
    pub fn compute_signature(signing_secret: &[u8], timestamp: &str, body: &[u8]) -> String {
        let mut mac = HmacSha256::new_from_slice(signing_secret).expect("HMAC any key");
        mac.update(timestamp.as_bytes());
        mac.update(body);
        hex_encode(&mac.finalize().into_bytes())
    }
}

/// Parse a SendGrid Inbound Parse multipart/form-data payload.  The
/// returned [`RawEmail`] carries the raw MIME blob extracted from the
/// `email` field; when absent, the parser falls back to reconstructing
/// a minimal RFC 5322 message from the convenience parts (`from`,
/// `to`, `subject`, `text`, `headers`).
///
/// `parts` is the form-field map decoded from the multipart body.
pub fn parse_sendgrid_form(parts: &HashMap<String, String>) -> Result<RawEmail, RelayParseError> {
    if let Some(raw) = parts.get("email") {
        return Ok(parsed_into_raw_email(0, raw.as_bytes().to_vec()));
    }
    // Fallback: build a minimal RFC 5322 message from the parsed
    // fields.
    let from = parts.get("from").map(|s| s.as_str()).unwrap_or("");
    let to = parts.get("to").map(|s| s.as_str()).unwrap_or("");
    let subject = parts.get("subject").map(|s| s.as_str()).unwrap_or("");
    let text = parts.get("text").map(|s| s.as_str()).unwrap_or("");
    if from.is_empty() || to.is_empty() {
        return Err(RelayParseError::MalformedPayload(
            "missing `email` raw MIME and missing `from`/`to` fallback fields".to_string(),
        ));
    }
    validate_header_value("from", from)?;
    validate_header_value("to", to)?;
    validate_header_value("subject", subject)?;
    let headers = parts.get("headers").map(|s| s.as_str()).unwrap_or("");
    let raw = format!("{headers}From: {from}\r\nTo: {to}\r\nSubject: {subject}\r\n\r\n{text}\r\n");
    Ok(parsed_into_raw_email(0, raw.into_bytes()))
}

/// The SendGrid Inbound Parse setting that makes it post the raw message as the
/// `email` field (<https://www.twilio.com/docs/sendgrid/for-developers/parsing-email/setting-up-the-inbound-parse-webhook>).
pub const SENDGRID_RAW_MIME_SETTING: &str =
    "enable \"POST the raw, full MIME message\" on the SendGrid Inbound Parse host";

/// The agent-mailbox delivery in a SendGrid Inbound Parse webhook: the raw
/// message (`email`, present only with [`SENDGRID_RAW_MIME_SETTING`]) and the
/// SMTP envelope (`envelope`, JSON `{"to": [...], "from": "..."}`). The
/// request signature is verified separately by the caller (the agent-mailbox
/// relay route verifies SendGrid's native ECDSA signature itself).
pub fn sendgrid_delivery(
    parts: &HashMap<String, Vec<u8>>,
) -> Result<RelayDelivery, RelayParseError> {
    let raw_mime = parts
        .get("email")
        .filter(|raw| !raw.is_empty())
        .ok_or(RelayParseError::RawMimeMissing(SENDGRID_RAW_MIME_SETTING))?
        .clone();
    let envelope = text_field(parts, "envelope")?
        .ok_or_else(|| RelayParseError::EnvelopeMissing("no `envelope` field".to_string()))?;
    #[derive(serde::Deserialize)]
    struct Envelope {
        #[serde(default)]
        to: Vec<String>,
        #[serde(default)]
        from: Option<String>,
    }
    let envelope: Envelope = serde_json::from_str(envelope).map_err(|e| {
        RelayParseError::MalformedPayload(format!("`envelope` is not the expected JSON: {e}"))
    })?;
    let mut envelope_to = Vec::with_capacity(envelope.to.len());
    for rcpt in envelope.to {
        validate_header_value("envelope.to", &rcpt)?;
        let rcpt = rcpt.trim();
        if !rcpt.is_empty() {
            envelope_to.push(rcpt.to_string());
        }
    }
    if envelope_to.is_empty() {
        return Err(RelayParseError::EnvelopeMissing(
            "`envelope.to` is empty".to_string(),
        ));
    }
    let envelope_from = match envelope.from {
        Some(from) => {
            validate_header_value("envelope.from", &from)?;
            Some(from.trim().to_string()).filter(|s| !s.is_empty())
        }
        None => None,
    };
    Ok(RelayDelivery {
        raw_mime,
        envelope_to,
        envelope_from,
    })
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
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
    fn sendgrid_verify_round_trip() {
        let secret = b"shared-secret";
        let ts = "1717584000";
        let body = b"the body bytes";
        let sig = SendgridVerifier::compute_signature(secret, ts, body);
        assert!(SendgridVerifier::verify(secret, ts, body, &sig).is_ok());
        assert!(SendgridVerifier::verify(secret, ts, body, "badsig").is_err());
    }

    /// The per-install relay reads an absent `relay_signing_secret` as `""`;
    /// an HMAC keyed with the empty string is computable by anyone, so the
    /// verifier must refuse it instead of accepting self-signed requests.
    #[test]
    fn sendgrid_verify_refuses_empty_signing_secret() {
        let ts = "1717584000";
        let body = b"the body bytes";
        let forged = SendgridVerifier::compute_signature(b"", ts, body);
        assert!(
            SendgridVerifier::verify(b"", ts, body, &forged).is_err(),
            "a request signed with the empty secret must not verify"
        );
    }

    #[test]
    fn sendgrid_parse_raw_email_field() {
        let mut parts = HashMap::new();
        parts.insert(
            "email".to_string(),
            "From: a\r\nSubject: x\r\n\r\nbody".to_string(),
        );
        let raw = parse_sendgrid_form(&parts).expect("parse");
        assert!(raw.raw.starts_with(b"From: a"));
    }

    #[test]
    fn sendgrid_parse_fallback_to_fields() {
        let mut parts = HashMap::new();
        parts.insert("from".to_string(), "alice@x.com".to_string());
        parts.insert("to".to_string(), "bot@y.com".to_string());
        parts.insert("subject".to_string(), "hi".to_string());
        parts.insert("text".to_string(), "body".to_string());
        let raw = parse_sendgrid_form(&parts).expect("parse");
        let s = std::str::from_utf8(&raw.raw).unwrap();
        assert!(s.contains("From: alice@x.com"));
        assert!(s.contains("Subject: hi"));
    }

    #[test]
    fn sendgrid_parse_rejects_when_no_email_no_fields() {
        let parts = HashMap::new();
        assert!(parse_sendgrid_form(&parts).is_err());
    }

    /// Without the raw `email` field the message is rebuilt from the
    /// convenience fields, and only when both `from` and `to` are given: a
    /// payload carrying just one of them is refused, as one carrying neither
    /// is, rather than rebuilt with an empty `From:` or `To:` header.
    ///
    /// Falsifying mutation: `||` -> `&&` in the `from`/`to` check of
    /// `parse_sendgrid_form` (sendgrid.rs), under which only a payload
    /// missing both is refused.
    #[test]
    fn sendgrid_parse_refuses_a_fallback_payload_missing_from_or_to() {
        let fallback = |from: Option<&str>, to: Option<&str>| {
            let mut parts = HashMap::new();
            if let Some(from) = from {
                parts.insert("from".to_string(), from.to_string());
            }
            if let Some(to) = to {
                parts.insert("to".to_string(), to.to_string());
            }
            parts.insert("subject".to_string(), "hi".to_string());
            parts.insert("text".to_string(), "body".to_string());
            parse_sendgrid_form(&parts)
        };
        fallback(Some("alice@x.com"), Some("bot@y.com")).expect("both given");
        for (from, to) in [(Some("alice@x.com"), None), (None, Some("bot@y.com"))] {
            match fallback(from, to) {
                Err(RelayParseError::MalformedPayload(msg)) => {
                    assert!(
                        msg.contains("fallback fields"),
                        "from {from:?}, to {to:?}: {msg}"
                    );
                }
                other => {
                    panic!("from {from:?}, to {to:?}: expected MalformedPayload, got {other:?}")
                }
            }
        }
    }

    /// Header-injection regression: a malicious sender supplying a
    /// `subject` that contains `\r\nBcc: attacker@evil` must NOT
    /// produce a MIME blob carrying the injected `Bcc:` header.
    #[test]
    fn sendgrid_parse_rejects_subject_header_injection() {
        let mut parts = HashMap::new();
        parts.insert("from".to_string(), "alice@x.com".to_string());
        parts.insert("to".to_string(), "bot@y.com".to_string());
        parts.insert(
            "subject".to_string(),
            "hi\r\nBcc: attacker@evil.com".to_string(),
        );
        parts.insert("text".to_string(), "body".to_string());
        let err = parse_sendgrid_form(&parts).expect_err("must reject CRLF in subject");
        match err {
            RelayParseError::MalformedPayload(msg) => {
                assert!(
                    msg.contains("subject"),
                    "error should name the offending field: {msg}"
                );
            }
            other => panic!("expected MalformedPayload, got {other:?}"),
        }
    }

    #[test]
    fn sendgrid_delivery_requires_raw_mime_and_envelope() {
        let mut parts: HashMap<String, Vec<u8>> = HashMap::new();
        parts.insert("text".to_string(), b"body".to_vec());
        parts.insert(
            "envelope".to_string(),
            br#"{"to":["a.login-x@ah.example.com"],"from":"b@x.com"}"#.to_vec(),
        );
        assert!(matches!(
            sendgrid_delivery(&parts),
            Err(RelayParseError::RawMimeMissing(_))
        ));
        parts.insert("email".to_string(), b"From: a\r\n\r\nbody".to_vec());
        let delivery = sendgrid_delivery(&parts).expect("delivery");
        assert_eq!(delivery.envelope_to, vec!["a.login-x@ah.example.com"]);
        assert_eq!(delivery.envelope_from.as_deref(), Some("b@x.com"));
        parts.insert("envelope".to_string(), br#"{"to":[]}"#.to_vec());
        assert!(matches!(
            sendgrid_delivery(&parts),
            Err(RelayParseError::EnvelopeMissing(_))
        ));
        parts.insert("envelope".to_string(), b"not json".to_vec());
        assert!(matches!(
            sendgrid_delivery(&parts),
            Err(RelayParseError::MalformedPayload(_))
        ));
    }

    /// Header-injection regression for the `from` field.
    #[test]
    fn sendgrid_parse_rejects_from_header_injection() {
        let mut parts = HashMap::new();
        parts.insert(
            "from".to_string(),
            "alice@x.com\r\nReply-To: attacker@evil.com".to_string(),
        );
        parts.insert("to".to_string(), "bot@y.com".to_string());
        parts.insert("subject".to_string(), "hi".to_string());
        parts.insert("text".to_string(), "body".to_string());
        assert!(parse_sendgrid_form(&parts).is_err());
    }

    /// The signature is the lowercase hex HMAC-SHA256, keyed with the signing
    /// secret, of the timestamp header's value followed by the raw body, with
    /// nothing between them. Checked against digests computed by an independent
    /// implementation (Python's `hmac` module; the first is the well-known
    /// HMAC-SHA256 example keyed with `"key"`), so a signer and a verifier that
    /// agree only with each other cannot pass. Whitespace around the header
    /// value is ignored.
    ///
    /// Falsifying mutations: `hex_encode` (sendgrid.rs) returning `""` or
    /// `"xyzzy"` — `compute_signature` and `verify` still agree with each
    /// other, but not with the provider.
    #[test]
    fn sendgrid_signature_is_the_hex_hmac_sha256_of_timestamp_then_body() {
        const FOX: &str = "f7bc83f430538424b13298e6aa6fb143ef4d59a14946175997479dbc2d1a3cd8";
        let fox = b"The quick brown fox jumps over the lazy dog";
        assert_eq!(SendgridVerifier::compute_signature(b"key", "", fox), FOX);
        assert_eq!(
            SendgridVerifier::compute_signature(
                b"key",
                "The quick brown fox ",
                b"jumps over the lazy dog"
            ),
            FOX,
            "the timestamp is hashed first, then the body"
        );
        assert!(SendgridVerifier::verify(b"key", "", fox, FOX).is_ok());

        let secret = b"sendgrid-signing-key-0123";
        let body = br#"{"email":"raw"}"#;
        let expected = "9d49b5f8ae0a402ec9b8d34853cb4179638f1def4d83638f4e3f93a507709151";
        assert_eq!(
            SendgridVerifier::compute_signature(secret, "1717584000", body),
            expected
        );
        assert!(SendgridVerifier::verify(secret, "1717584000", body, expected).is_ok());
        assert!(
            SendgridVerifier::verify(secret, "1717584000", body, &format!(" {expected}\r\n"))
                .is_ok(),
            "whitespace around the header value is ignored"
        );
    }

    /// A signature of the right length is refused when any one of its
    /// characters differs from the expected one, and so is the signature of
    /// another body or another timestamp: the comparison covers every byte,
    /// not only the length.
    ///
    /// Falsifying mutation: `constant_time_eq` (sendgrid.rs) accumulating the
    /// differences with `&=` instead of `|=` — every 64-character signature
    /// verifies.
    #[test]
    fn sendgrid_verify_refuses_a_forged_signature_of_the_right_length() {
        let secret = b"sendgrid-signing-key-0123";
        let ts = "1717584000";
        let body = b"the body bytes";
        let good = SendgridVerifier::compute_signature(secret, ts, body);
        assert!(SendgridVerifier::verify(secret, ts, body, &good).is_ok());
        for index in [0, good.len() / 2, good.len() - 1] {
            let mut forged = good.clone().into_bytes();
            forged[index] = if forged[index] == b'0' { b'1' } else { b'0' };
            let forged = String::from_utf8(forged).expect("hex");
            assert!(
                matches!(
                    SendgridVerifier::verify(secret, ts, body, &forged),
                    Err(RelayParseError::SignatureFailed(_))
                ),
                "one character changed at {index}: {forged}"
            );
        }
        for forged in [
            SendgridVerifier::compute_signature(secret, ts, b"another body"),
            SendgridVerifier::compute_signature(secret, "1717584001", body),
            SendgridVerifier::compute_signature(b"another-signing-key-01", ts, body),
            "0".repeat(64),
        ] {
            assert!(
                SendgridVerifier::verify(secret, ts, body, &forged).is_err(),
                "{forged}"
            );
        }
    }
}
