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
//!
//! Empty credentials are refused twice: when the relay is configured
//! ([`PostmarkCredentials::new`]) and on every request
//! ([`PostmarkAuth::verify`]). Empty ones would match
//! `Authorization: Basic Og==` — the base64 of `:` — which anyone can send.

use base64::Engine;
use zeroize::Zeroizing;

use super::common::{
    POSTMARK_BASIC_PASSWORD_FIELD, POSTMARK_BASIC_USER_FIELD, RelayConfigError, RelayDelivery,
    RelayParseError, RelayProvider, parsed_into_raw_email, relay_secret_rule_violation,
    split_recipients, validate_header_value,
};
use crate::adapters::email::client::RawEmail;

/// Auth verifier for Postmark Inbound webhooks.
pub struct PostmarkAuth;

impl PostmarkAuth {
    /// Verify the `Authorization` header.
    ///
    /// `auth_header` is the value of the `Authorization` request
    /// header (the `"Basic <base64>"` form).  `expected_user` +
    /// `expected_pass` are the credentials configured in Postmark; when
    /// either is empty or blank every request is refused, since empty
    /// credentials would accept `Basic Og==`.
    pub fn verify(
        auth_header: &str,
        expected_user: &str,
        expected_pass: &str,
    ) -> Result<(), RelayParseError> {
        if expected_user.trim().is_empty() || expected_pass.trim().is_empty() {
            return Err(RelayParseError::SignatureFailed(
                "no Postmark Basic credentials are configured (empty user or password)".to_string(),
            ));
        }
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

/// The Basic credentials a Postmark relay webhook verifies requests with,
/// refused at configuration time when unusable ([`Self::new`]). `Debug`
/// shows the user only.
#[derive(Clone)]
pub struct PostmarkCredentials {
    user: String,
    password: Zeroizing<String>,
}

impl std::fmt::Debug for PostmarkCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PostmarkCredentials")
            .field("user", &self.user)
            .field("password", &"<redacted>")
            .finish()
    }
}

impl PostmarkCredentials {
    /// Accept `user` and `password` (an install's `postmark_basic_user` and
    /// `postmark_basic_password`) as the webhook's Basic credentials. An
    /// empty or blank one is refused, since it would accept `Basic Og==`; so
    /// is a user containing `:`, which Basic authentication cannot carry
    /// ([RFC 7617 §2](https://www.rfc-editor.org/rfc/rfc7617#section-2)), or
    /// one that is not printable ASCII, and a password that breaks the
    /// [`super::common::RELAY_SECRET_MIN_LEN`] rule.
    pub fn new(user: &str, password: &str) -> Result<Self, RelayConfigError> {
        let provider = RelayProvider::Postmark.name();
        if user.trim().is_empty() {
            return Err(RelayConfigError::EmptySecret {
                provider,
                field: POSTMARK_BASIC_USER_FIELD,
            });
        }
        if password.trim().is_empty() {
            return Err(RelayConfigError::EmptySecret {
                provider,
                field: POSTMARK_BASIC_PASSWORD_FIELD,
            });
        }
        if user.contains(':') {
            return Err(RelayConfigError::InvalidSecret {
                provider,
                field: POSTMARK_BASIC_USER_FIELD,
                reason: "contains `:`, which a Basic user cannot",
            });
        }
        if !user.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(RelayConfigError::InvalidSecret {
                provider,
                field: POSTMARK_BASIC_USER_FIELD,
                reason: "must be printable ASCII without spaces",
            });
        }
        if let Some(reason) = relay_secret_rule_violation(password) {
            return Err(RelayConfigError::InvalidSecret {
                provider,
                field: POSTMARK_BASIC_PASSWORD_FIELD,
                reason,
            });
        }
        Ok(Self {
            user: user.to_owned(),
            password: Zeroizing::new(password.to_owned()),
        })
    }

    /// The configured user.
    pub fn user(&self) -> &str {
        &self.user
    }

    /// Verify a request's `Authorization` header ([`PostmarkAuth::verify`]).
    pub fn verify(&self, auth_header: &str) -> Result<(), RelayParseError> {
        PostmarkAuth::verify(auth_header, &self.user, &self.password)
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

    /// An install or deployment whose Basic credentials are empty must not
    /// accept the request that presents empty ones: `Basic Og==` is the
    /// base64 of `:`, which anyone can send.
    #[test]
    fn postmark_auth_refuses_empty_configured_credentials() {
        let empty_both = "Basic Og==";
        assert!(
            PostmarkAuth::verify(empty_both, "", "").is_err(),
            "`Basic Og==` must not authenticate against empty credentials"
        );
        let b64 = |s: &str| base64::engine::general_purpose::STANDARD.encode(s);
        let user_only = format!("Basic {}", b64("ah-user:"));
        assert!(
            PostmarkAuth::verify(&user_only, "ah-user", "").is_err(),
            "an empty configured password must refuse every request"
        );
        let pass_only = format!("Basic {}", b64(":ah-pass"));
        assert!(
            PostmarkAuth::verify(&pass_only, "", "ah-pass").is_err(),
            "an empty configured user must refuse every request"
        );
        let blank = format!("Basic {}", b64(" : "));
        assert!(
            PostmarkAuth::verify(&blank, " ", " ").is_err(),
            "blank configured credentials are empty ones"
        );
    }

    /// Start-up refuses empty Postmark credentials, naming the field, so a
    /// relay that would accept `Basic Og==` never starts.
    #[test]
    fn postmark_credentials_refuse_empty_values_at_startup() {
        for (user, pass, field) in [
            ("", "", "postmark_basic_user"),
            ("", "ah-pass", "postmark_basic_user"),
            ("ah-user", "", "postmark_basic_password"),
            ("  ", "ah-pass", "postmark_basic_user"),
        ] {
            let err = PostmarkCredentials::new(user, pass).expect_err("empty credentials");
            assert!(
                matches!(err, RelayConfigError::EmptySecret { .. }),
                "{err:?}"
            );
            let text = err.to_string();
            assert!(text.contains(field) && text.contains("Postmark"), "{text}");
        }
        assert!(matches!(
            PostmarkCredentials::new("ah:user", "ah-pass-0123456789"),
            Err(RelayConfigError::InvalidSecret { .. })
        ));
        for (user, pass, field) in [
            ("ah user", "ah-pass-0123456789", "postmark_basic_user"),
            ("ah-user", "ah-pass", "postmark_basic_password"),
            ("ah-user", "ah-pass 0123456789", "postmark_basic_password"),
        ] {
            let err = PostmarkCredentials::new(user, pass).expect_err("unusable credentials");
            assert!(
                matches!(err, RelayConfigError::InvalidSecret { field: f, .. } if f == field),
                "{user:?}/{pass:?}: {err:?}"
            );
        }
        let creds = PostmarkCredentials::new("ah-user", "ah-pass-0123456789").expect("usable");
        assert!(creds.verify("Basic Og==").is_err());
        let good = format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode("ah-user:ah-pass-0123456789")
        );
        assert!(creds.verify(&good).is_ok());
        assert!(
            !format!("{creds:?}").contains("ah-pass"),
            "Debug must not print the password"
        );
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

    /// Without a `RawEmail` field the message is rebuilt from the parsed
    /// fields, and only when both `From` and `To` are given: a payload
    /// carrying just one of them is refused, as one carrying neither is,
    /// rather than rebuilt with an empty `From:` or `To:` header.
    ///
    /// Falsifying mutation: `||` -> `&&` in the From/To check of
    /// `parse_postmark_json` (postmark.rs), under which only a payload
    /// missing both is refused.
    #[test]
    fn postmark_parse_refuses_a_fallback_payload_missing_from_or_to() {
        let fallback = |from: Option<&str>, to: Option<&str>| {
            let mut payload = serde_json::json!({ "Subject": "hi", "TextBody": "body" });
            if let Some(from) = from {
                payload["From"] = from.into();
            }
            if let Some(to) = to {
                payload["To"] = to.into();
            }
            parse_postmark_json(&payload)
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

    /// Configured credentials expose their Basic user, and their `Debug`
    /// shows that user while redacting the password (`PostmarkCredentials`
    /// documentation).
    ///
    /// Falsifying mutations: `PostmarkCredentials::user` returning `""` or
    /// `"xyzzy"`; the `Debug` implementation of `PostmarkCredentials` writing
    /// nothing.
    #[test]
    fn postmark_credentials_show_the_user_and_redact_the_password() {
        let creds = PostmarkCredentials::new("ah-user", "ah-pass-0123456789").expect("usable");
        assert_eq!(creds.user(), "ah-user");
        let debug = format!("{creds:?}");
        assert!(
            debug.contains("PostmarkCredentials") && debug.contains("ah-user"),
            "Debug names the user: {debug}"
        );
        assert!(debug.contains("<redacted>"), "{debug}");
        assert!(!debug.contains("0123456789"), "{debug}");
    }

    /// Presented credentials of the configured lengths that differ from the
    /// configured ones in a single character are refused, in the user as in
    /// the password: the comparison covers every byte, not only the length.
    ///
    /// Falsifying mutation: `constant_time_eq` (postmark.rs) accumulating the
    /// differences with `&=` instead of `|=` — any user and password of the
    /// configured lengths are accepted.
    #[test]
    fn postmark_auth_refuses_credentials_that_differ_only_in_content() {
        let basic = |s: &str| {
            format!(
                "Basic {}",
                base64::engine::general_purpose::STANDARD.encode(s)
            )
        };
        let creds = PostmarkCredentials::new("ah-user", "ah-pass-0123456789").expect("usable");
        assert!(creds.verify(&basic("ah-user:ah-pass-0123456789")).is_ok());
        for presented in [
            "ah-user:ah-pass-0123456788",
            "ah-usex:ah-pass-0123456789",
            "xxxxxxx:xxxxxxxxxxxxxxxxxx",
        ] {
            assert!(
                matches!(
                    creds.verify(&basic(presented)),
                    Err(RelayParseError::SignatureFailed(_))
                ),
                "{presented}"
            );
        }
    }
}
