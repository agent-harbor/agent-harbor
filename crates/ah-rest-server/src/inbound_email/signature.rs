// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Request signatures of the inbound message API.
//!
//! An adapter signs every request with HMAC-SHA256
//! ([RFC 2104](https://www.rfc-editor.org/rfc/rfc2104)) under its own key and
//! sends the result in
//!
//! ```text
//! X-AH-Signature: keyid=<id>, ts=<unix seconds>, nonce=<random>, sig=<hex>
//! ```
//!
//! The MAC input is the **canonical signing string**: these fields, joined
//! with a single LF (`0x0A`), with no trailing LF:
//!
//! ```text
//! AH-INBOUND-EMAIL-V1
//! <method>                 uppercase, "POST"
//! <path>                   the request path as sent, without the query string
//! <ts>                     the ts= value
//! <nonce>                  the nonce= value
//! <envelope-from>          X-AH-Envelope-From as sent (empty when absent)
//! <received-at>            X-AH-Received-At
//! <n>                      the number of X-AH-Envelope-To values, in decimal
//! <envelope-to 1>          each X-AH-Envelope-To value, in the order received
//! ...
//! <envelope-to n>
//! <body-sha256>            lowercase hex SHA-256 of the request body
//! ```
//!
//! Header values enter the string exactly as sent, minus surrounding spaces
//! and tabs (which HTTP does not treat as part of a field value). No field can
//! contain a LF, so the string is unambiguous.
//!
//! The **request digest** is the lowercase hex SHA-256 of the same string with
//! the `<ts>` line left out. It identifies a delivery independently of when it
//! was signed, which is what retry deduplication compares.
//!
//! The authoritative description, with a published test vector, is
//! `specs/Communication-Channels.md` §"The inbound message API".

use std::fmt;

use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

type HmacSha256 = Hmac<Sha256>;

/// First line of the canonical signing string; names the scheme and version.
pub const SIGNATURE_SCHEME: &str = "AH-INBOUND-EMAIL-V1";

/// Longest accepted `keyid` value.
pub const MAX_KEY_ID_LEN: usize = 64;
/// Shortest accepted `nonce` value (16 characters of base64url carry 96 bits).
pub const MIN_NONCE_LEN: usize = 16;
/// Longest accepted `nonce` value.
pub const MAX_NONCE_LEN: usize = 128;
/// Length of the hex-encoded HMAC-SHA256 `sig` value.
pub const SIGNATURE_HEX_LEN: usize = 64;

/// A parsed `X-AH-Signature` header.
#[derive(Clone, PartialEq, Eq)]
pub struct SignatureHeader {
    /// The adapter key id.
    pub key_id: String,
    /// The signing time, Unix seconds, exactly as sent (it is part of the
    /// signed string).
    pub timestamp: String,
    /// The parsed signing time.
    pub timestamp_secs: i64,
    /// The per-delivery nonce.
    pub nonce: String,
    /// The 32-byte HMAC.
    pub signature: [u8; 32],
}

impl fmt::Debug for SignatureHeader {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The MAC is not secret, but it is noise in logs; the key id, time and
        // nonce are what an operator needs.
        f.debug_struct("SignatureHeader")
            .field("key_id", &self.key_id)
            .field("timestamp", &self.timestamp)
            .field("nonce", &self.nonce)
            .finish_non_exhaustive()
    }
}

/// Why an `X-AH-Signature` header is malformed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SignatureHeaderError {
    /// A parameter is not of the form `name=value`.
    #[error("parameter `{0}` is not of the form name=value")]
    BadParameter(String),
    /// A parameter name other than keyid, ts, nonce and sig.
    #[error("unknown parameter `{0}`")]
    UnknownParameter(String),
    /// A parameter appears more than once.
    #[error("parameter `{0}` appears more than once")]
    DuplicateParameter(&'static str),
    /// A required parameter is missing.
    #[error("parameter `{0}` is missing")]
    MissingParameter(&'static str),
    /// A parameter value violates its syntax.
    #[error("parameter `{name}` is invalid: {reason}")]
    InvalidValue {
        /// The parameter.
        name: &'static str,
        /// What is wrong with it.
        reason: &'static str,
    },
}

impl SignatureHeader {
    /// Parse an `X-AH-Signature` value: comma-separated `name=value`
    /// parameters, optional spaces around each, every one of `keyid`, `ts`,
    /// `nonce` and `sig` exactly once, in any order.
    pub fn parse(value: &str) -> Result<Self, SignatureHeaderError> {
        let mut key_id = None;
        let mut timestamp = None;
        let mut nonce = None;
        let mut sig = None;
        for parameter in value.split(',') {
            let parameter = parameter.trim_matches(|c| c == ' ' || c == '\t');
            let (name, val) = parameter
                .split_once('=')
                .ok_or_else(|| SignatureHeaderError::BadParameter(truncate(parameter)))?;
            let (slot, name): (&mut Option<&str>, &'static str) = match name {
                "keyid" => (&mut key_id, "keyid"),
                "ts" => (&mut timestamp, "ts"),
                "nonce" => (&mut nonce, "nonce"),
                "sig" => (&mut sig, "sig"),
                other => return Err(SignatureHeaderError::UnknownParameter(truncate(other))),
            };
            if slot.replace(val).is_some() {
                return Err(SignatureHeaderError::DuplicateParameter(name));
            }
        }

        let key_id = key_id.ok_or(SignatureHeaderError::MissingParameter("keyid"))?;
        if key_id.is_empty() || key_id.len() > MAX_KEY_ID_LEN || !key_id.bytes().all(is_key_id_byte)
        {
            return Err(SignatureHeaderError::InvalidValue {
                name: "keyid",
                reason: "must be 1-64 characters of [A-Za-z0-9._-]",
            });
        }

        let timestamp = timestamp.ok_or(SignatureHeaderError::MissingParameter("ts"))?;
        let timestamp_secs =
            parse_unix_seconds(timestamp).ok_or(SignatureHeaderError::InvalidValue {
                name: "ts",
                reason: "must be Unix seconds in decimal digits",
            })?;

        let nonce = nonce.ok_or(SignatureHeaderError::MissingParameter("nonce"))?;
        if !(MIN_NONCE_LEN..=MAX_NONCE_LEN).contains(&nonce.len())
            || !nonce.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err(SignatureHeaderError::InvalidValue {
                name: "nonce",
                reason: "must be 16-128 characters of [A-Za-z0-9_-]",
            });
        }

        let sig = sig.ok_or(SignatureHeaderError::MissingParameter("sig"))?;
        let mut signature = [0u8; 32];
        if sig.len() != SIGNATURE_HEX_LEN || hex::decode_to_slice(sig, &mut signature).is_err() {
            return Err(SignatureHeaderError::InvalidValue {
                name: "sig",
                reason: "must be 64 hexadecimal digits",
            });
        }

        Ok(Self {
            key_id: key_id.to_string(),
            timestamp: timestamp.to_string(),
            timestamp_secs,
            nonce: nonce.to_string(),
            signature,
        })
    }
}

/// Render an `X-AH-Signature` header value. Used by adapters written in Rust
/// and by tests.
pub fn format_signature_header(
    key_id: &str,
    timestamp: &str,
    nonce: &str,
    signature: &[u8; 32],
) -> String {
    format!(
        "keyid={key_id}, ts={timestamp}, nonce={nonce}, sig={}",
        hex::encode(signature)
    )
}

/// The signed content of one request (everything but the key and the MAC).
#[derive(Debug, Clone, Copy)]
pub struct SignedRequest<'a> {
    /// HTTP method, uppercase.
    pub method: &'a str,
    /// Request path as sent, without the query string.
    pub path: &'a str,
    /// The `ts=` value exactly as sent.
    pub timestamp: &'a str,
    /// The `nonce=` value.
    pub nonce: &'a str,
    /// The `X-AH-Envelope-From` value as sent (empty when absent).
    pub envelope_from: &'a str,
    /// The `X-AH-Received-At` value.
    pub received_at: &'a str,
    /// The `X-AH-Envelope-To` values, in the order received.
    pub envelope_to: &'a [String],
    /// Lowercase hex SHA-256 of the body.
    pub body_sha256_hex: &'a str,
}

impl SignedRequest<'_> {
    /// The canonical signing string (module documentation).
    pub fn canonical_string(&self) -> String {
        self.join(true)
    }

    /// The request digest: lowercase hex SHA-256 of the canonical string
    /// without its timestamp line.
    pub fn request_digest(&self) -> String {
        hex::encode(Sha256::digest(self.join(false).as_bytes()))
    }

    fn join(&self, with_timestamp: bool) -> String {
        let count = self.envelope_to.len().to_string();
        let mut fields: Vec<&str> = Vec::with_capacity(9 + self.envelope_to.len());
        fields.push(SIGNATURE_SCHEME);
        fields.push(self.method);
        fields.push(self.path);
        if with_timestamp {
            fields.push(self.timestamp);
        }
        fields.push(self.nonce);
        fields.push(self.envelope_from);
        fields.push(self.received_at);
        fields.push(&count);
        fields.extend(self.envelope_to.iter().map(String::as_str));
        fields.push(self.body_sha256_hex);
        fields.join("\n")
    }
}

/// Lowercase hex SHA-256 of `body`.
pub fn body_sha256_hex(body: &[u8]) -> String {
    hex::encode(Sha256::digest(body))
}

/// HMAC-SHA256 of `canonical` under `key`.
pub fn compute_signature(key: &[u8], canonical: &str) -> [u8; 32] {
    // HMAC accepts keys of any length (RFC 2104 §2), so this never fails.
    let mut mac = <HmacSha256 as Mac>::new_from_slice(key)
        .unwrap_or_else(|_| unreachable!("HMAC-SHA256 accepts keys of any length"));
    mac.update(canonical.as_bytes());
    mac.finalize().into_bytes().into()
}

/// Whether `signature` is the HMAC-SHA256 of `canonical` under `key`. The
/// comparison is constant-time (`hmac::Mac::verify_slice`).
pub fn verify_signature(key: &[u8], canonical: &str, signature: &[u8; 32]) -> bool {
    let Ok(mut mac) = <HmacSha256 as Mac>::new_from_slice(key) else {
        return false;
    };
    mac.update(canonical.as_bytes());
    mac.verify_slice(signature).is_ok()
}

fn is_key_id_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-'
}

/// Unix seconds as 1-12 decimal digits (no sign, no leading `+`), which covers
/// every date up to the year 33658.
fn parse_unix_seconds(value: &str) -> Option<i64> {
    if value.is_empty() || value.len() > 12 || !value.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    value.parse().ok()
}

/// Bound attacker-controlled text quoted back in an error message.
fn truncate(value: &str) -> String {
    value.chars().take(32).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIG: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    #[test]
    #[serial_test::parallel(env)]
    fn parses_parameters_in_any_order_with_spaces() {
        let parsed = SignatureHeader::parse(&format!(
            "sig={SIG} ,nonce=AAAAAAAAAAAAAAAA,  ts=1760529600, keyid=cf-worker.1"
        ))
        .expect("parses");
        assert_eq!(parsed.key_id, "cf-worker.1");
        assert_eq!(parsed.timestamp_secs, 1_760_529_600);
        assert_eq!(parsed.nonce, "AAAAAAAAAAAAAAAA");
        assert_eq!(hex::encode(parsed.signature), SIG);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn rejects_malformed_headers() {
        let ok_tail = format!("nonce=AAAAAAAAAAAAAAAA, sig={SIG}");
        let cases = [
            format!("keyid=k, ts=1, {ok_tail}, ts=2"),
            format!("keyid=k, ts=1, {ok_tail}, alg=x"),
            format!("keyid=k, {ok_tail}"),
            format!("keyid=, ts=1, {ok_tail}"),
            format!("keyid=k k, ts=1, {ok_tail}"),
            format!("keyid=k, ts=-1, {ok_tail}"),
            format!("keyid=k, ts=1.5, {ok_tail}"),
            format!("keyid=k, ts=1, nonce=short, sig={SIG}"),
            format!("keyid=k, ts=1, nonce=AAAAAAAAAAAAAAA!, sig={SIG}"),
            "keyid=k, ts=1, nonce=AAAAAAAAAAAAAAAA, sig=abc".to_string(),
            format!(
                "keyid=k, ts=1, nonce=AAAAAAAAAAAAAAAA, sig={}",
                "zz".repeat(32)
            ),
            format!("keyid k, ts=1, {ok_tail}"),
        ];
        for case in cases {
            assert!(
                SignatureHeader::parse(&case).is_err(),
                "{case} must be refused"
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn signature_round_trips_and_rejects_tampering() {
        let to = vec!["a.manager@mail.example.com".to_string()];
        let body_hash = body_sha256_hex(b"From: x@example.com\r\n\r\nhi");
        let request = SignedRequest {
            method: "POST",
            path: "/api/v1/inbound-email/messages",
            timestamp: "1760529600",
            nonce: "AAAAAAAAAAAAAAAA",
            envelope_from: "",
            received_at: "2026-10-15T12:00:00Z",
            envelope_to: &to,
            body_sha256_hex: &body_hash,
        };
        let sig = compute_signature(b"secret", &request.canonical_string());
        assert!(verify_signature(
            b"secret",
            &request.canonical_string(),
            &sig
        ));
        assert!(!verify_signature(
            b"other",
            &request.canonical_string(),
            &sig
        ));
        let retimed = SignedRequest {
            timestamp: "1760529601",
            ..request
        };
        assert!(!verify_signature(
            b"secret",
            &retimed.canonical_string(),
            &sig
        ));
        assert_eq!(retimed.request_digest(), request.request_digest());
        let other_body = body_sha256_hex(b"different");
        let rebodied = SignedRequest {
            body_sha256_hex: &other_body,
            ..request
        };
        assert_ne!(rebodied.request_digest(), request.request_digest());
    }
}
