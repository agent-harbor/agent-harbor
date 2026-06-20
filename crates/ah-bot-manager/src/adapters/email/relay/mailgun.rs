// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Mailgun Routes inbound webhook parser + signature verifier.
//!
//! Mailgun posts inbound emails as `multipart/form-data` with parts:
//!   - `body-mime` — the raw MIME blob (when "Forward (raw)" route).
//!   - `From`, `To`, `subject`, `body-plain`, `body-html`, `Message-Id`,
//!     `In-Reply-To`, `References` — parsed convenience fields.
//!
//! Signature: HMAC-SHA256 over `timestamp + token`.  Headers/fields:
//!   - `timestamp` — Unix timestamp form field.
//!   - `token` — random per-request nonce form field.
//!   - `signature` — hex-encoded HMAC form field.
//!
//! Replay defense: Mailgun's docs recommend rejecting requests whose
//! `timestamp` is more than ±2 minutes from the server's clock; M3
//! enforces a 5-minute window (looser to accommodate test clock skew).

use hmac::{Hmac, Mac};
use sha2::Sha256;
use std::collections::HashMap;

use super::common::{RelayParseError, parsed_into_raw_email, validate_header_value};
use crate::adapters::email::client::RawEmail;

type HmacSha256 = Hmac<Sha256>;

/// Maximum allowed clock skew between Mailgun's timestamp and the AH
/// server's clock.  Rejects replays older than this window.
pub const MAILGUN_MAX_AGE_SECS: i64 = 300;

/// Signature verifier for Mailgun Routes inbound webhooks.
pub struct MailgunVerifier;

impl MailgunVerifier {
    /// Verify the request signature.
    ///
    /// `timestamp` + `token` come from form fields; `signature` is the
    /// claimed hex-encoded HMAC.  `now_secs` is the current Unix
    /// timestamp (caller supplies it for test determinism).
    pub fn verify(
        api_key: &[u8],
        timestamp: &str,
        token: &str,
        signature: &str,
        now_secs: i64,
    ) -> Result<(), RelayParseError> {
        let ts_int: i64 = timestamp
            .parse()
            .map_err(|_| RelayParseError::SignatureFailed("non-numeric timestamp".to_string()))?;
        if (now_secs - ts_int).abs() > MAILGUN_MAX_AGE_SECS {
            return Err(RelayParseError::SignatureFailed(
                "timestamp out of window".to_string(),
            ));
        }
        let mut mac = HmacSha256::new_from_slice(api_key)
            .map_err(|e| RelayParseError::SignatureFailed(format!("key init: {e}")))?;
        // Mailgun's signing scheme: HMAC over `timestamp + token`.
        mac.update(timestamp.as_bytes());
        mac.update(token.as_bytes());
        let computed = mac.finalize().into_bytes();
        let computed_hex = hex_encode(&computed);
        if !constant_time_eq(computed_hex.as_bytes(), signature.trim().as_bytes()) {
            return Err(RelayParseError::SignatureFailed(
                "HMAC mismatch".to_string(),
            ));
        }
        Ok(())
    }

    /// Compute the canonical signature.  Used by tests.
    pub fn compute_signature(api_key: &[u8], timestamp: &str, token: &str) -> String {
        let mut mac = HmacSha256::new_from_slice(api_key).expect("HMAC any key");
        mac.update(timestamp.as_bytes());
        mac.update(token.as_bytes());
        hex_encode(&mac.finalize().into_bytes())
    }
}

/// Parse a Mailgun multipart/form-data inbound payload.  Prefers the
/// `body-mime` raw field; falls back to reconstructing a minimal RFC
/// 5322 message from the convenience fields.
pub fn parse_mailgun_form(parts: &HashMap<String, String>) -> Result<RawEmail, RelayParseError> {
    if let Some(raw) = parts.get("body-mime") {
        return Ok(parsed_into_raw_email(0, raw.as_bytes().to_vec()));
    }
    let from = parts
        .get("From")
        .or_else(|| parts.get("from"))
        .map(|s| s.as_str())
        .unwrap_or("");
    let to = parts
        .get("To")
        .or_else(|| parts.get("to"))
        .or_else(|| parts.get("recipient"))
        .map(|s| s.as_str())
        .unwrap_or("");
    let subject = parts.get("subject").map(|s| s.as_str()).unwrap_or("");
    let text = parts
        .get("body-plain")
        .or_else(|| parts.get("stripped-text"))
        .map(|s| s.as_str())
        .unwrap_or("");
    let message_id = parts.get("Message-Id").map(|s| s.as_str()).unwrap_or("");
    if from.is_empty() || to.is_empty() {
        return Err(RelayParseError::MalformedPayload(
            "missing `body-mime` and missing From/To fallback fields".to_string(),
        ));
    }
    validate_header_value("From", from)?;
    validate_header_value("To", to)?;
    validate_header_value("Subject", subject)?;
    validate_header_value("Message-Id", message_id)?;
    let msg_id_header = if message_id.is_empty() {
        String::new()
    } else {
        format!("Message-ID: {message_id}\r\n")
    };
    let raw =
        format!("From: {from}\r\nTo: {to}\r\nSubject: {subject}\r\n{msg_id_header}\r\n{text}\r\n");
    Ok(parsed_into_raw_email(0, raw.into_bytes()))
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
    fn mailgun_verify_round_trip() {
        let key = b"api-key";
        let ts = "1717584000";
        let token = "tok-1234";
        let now: i64 = 1717584010;
        let sig = MailgunVerifier::compute_signature(key, ts, token);
        assert!(MailgunVerifier::verify(key, ts, token, &sig, now).is_ok());
        assert!(MailgunVerifier::verify(key, ts, token, "badsig", now).is_err());
    }

    #[test]
    fn mailgun_verify_rejects_old_timestamp() {
        let key = b"api-key";
        let ts = "1700000000";
        let token = "tok";
        let now: i64 = 1717584000;
        let sig = MailgunVerifier::compute_signature(key, ts, token);
        assert!(MailgunVerifier::verify(key, ts, token, &sig, now).is_err());
    }

    #[test]
    fn mailgun_parse_body_mime_field() {
        let mut parts = HashMap::new();
        parts.insert("body-mime".to_string(), "From: a\r\n\r\nbody".to_string());
        let raw = parse_mailgun_form(&parts).expect("parse");
        assert!(raw.raw.starts_with(b"From: a"));
    }

    #[test]
    fn mailgun_parse_fallback() {
        let mut parts = HashMap::new();
        parts.insert("From".to_string(), "alice@x.com".to_string());
        parts.insert("To".to_string(), "bot@y.com".to_string());
        parts.insert("subject".to_string(), "hi".to_string());
        parts.insert("body-plain".to_string(), "the body".to_string());
        let raw = parse_mailgun_form(&parts).expect("parse");
        let s = std::str::from_utf8(&raw.raw).unwrap();
        assert!(s.contains("From: alice@x.com"));
        assert!(s.contains("the body"));
    }

    /// Header-injection regression: a malicious sender supplying a
    /// `subject` containing `\r\nBcc: ...` must NOT result in a MIME
    /// blob carrying the injected `Bcc:` header.
    #[test]
    fn mailgun_parse_rejects_subject_header_injection() {
        let mut parts = HashMap::new();
        parts.insert("From".to_string(), "alice@x.com".to_string());
        parts.insert("To".to_string(), "bot@y.com".to_string());
        parts.insert(
            "subject".to_string(),
            "hi\r\nBcc: attacker@evil.com".to_string(),
        );
        parts.insert("body-plain".to_string(), "the body".to_string());
        assert!(parse_mailgun_form(&parts).is_err());
    }

    /// Header-injection regression for the `Message-Id` field.
    #[test]
    fn mailgun_parse_rejects_message_id_header_injection() {
        let mut parts = HashMap::new();
        parts.insert("From".to_string(), "alice@x.com".to_string());
        parts.insert("To".to_string(), "bot@y.com".to_string());
        parts.insert("subject".to_string(), "hi".to_string());
        parts.insert(
            "Message-Id".to_string(),
            "abc\r\nReply-To: attacker@evil.com".to_string(),
        );
        parts.insert("body-plain".to_string(), "body".to_string());
        assert!(parse_mailgun_form(&parts).is_err());
    }
}
