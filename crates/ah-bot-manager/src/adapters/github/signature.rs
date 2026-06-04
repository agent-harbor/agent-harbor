// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! GitHub webhook signature verification.
//!
//! Per GitHub's documentation
//! (<https://docs.github.com/en/webhooks/using-webhooks/validating-webhook-deliveries>):
//!
//! GitHub signs every inbound webhook with an HMAC-SHA256 digest of the
//! raw request body, keyed by the App's webhook secret.  The signature
//! is published as a single header:
//!
//! ```text
//! X-Hub-Signature-256: sha256=<hex>
//! ```
//!
//! There is no timestamp in the signed payload (unlike Slack), so the
//! verifier is one HMAC compare with no replay-window check.  Replay
//! protection is provided by the
//! [`crate::adapters::github::events`] dedup layer keyed on
//! `X-GitHub-Delivery`.
//!
//! No `octocrab` dependency: ~40 LOC, pure-Rust, runs on any
//! `tokio` runtime.

use hmac::{Hmac, Mac};
use sha2::Sha256;

/// HTTP header carrying the `sha256=<hex>` signature.
pub const GITHUB_SIGNATURE_HEADER: &str = "X-Hub-Signature-256";

/// HTTP header carrying the canonical idempotency key
/// ([`crate::adapters::github::events::ParsedGitHubEvent::delivery_id`]).
pub const GITHUB_DELIVERY_HEADER: &str = "X-GitHub-Delivery";

/// HTTP header carrying the event kind (`"issue_comment"`,
/// `"pull_request_review_comment"`, `"discussion_comment"`, etc.).
pub const GITHUB_EVENT_HEADER: &str = "X-GitHub-Event";

/// Errors returned by [`verify_signature`].
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum SignatureError {
    /// `X-Hub-Signature-256` did not begin with the expected
    /// `sha256=` prefix.
    #[error("signature header missing sha256= prefix")]
    MissingVersionPrefix,
    /// `X-Hub-Signature-256` hex-decoded to an unexpected byte length.
    #[error("signature is malformed (not hex / wrong length)")]
    Malformed,
    /// HMAC mismatch — either body tampering or wrong webhook secret.
    #[error("signature mismatch")]
    Mismatch,
}

/// Verify a GitHub webhook signature against `body` using
/// `webhook_secret`.
///
/// * `webhook_secret`: bytes of the App's webhook secret (configured
///   on the GitHub App's "Webhook secret" field — a printable ASCII
///   string in production).
/// * `body`: raw bytes of the request body (case-sensitive — must
///   match the exact bytes GitHub signed, NOT a re-serialized form).
/// * `signature_header`: value of `X-Hub-Signature-256`
///   (`"sha256=<hex>"`).
///
/// Returns `Ok(())` on success, [`SignatureError`] on any rejection.
/// The comparison itself uses `hmac::Mac::verify_slice`, which is
/// constant-time.
pub fn verify_signature(
    webhook_secret: &[u8],
    body: &[u8],
    signature_header: &str,
) -> Result<(), SignatureError> {
    let hex_part = signature_header
        .strip_prefix("sha256=")
        .ok_or(SignatureError::MissingVersionPrefix)?;
    let expected = hex_decode(hex_part).ok_or(SignatureError::Malformed)?;
    if expected.len() != 32 {
        // SHA-256 always yields 32 bytes; anything else is malformed.
        return Err(SignatureError::Malformed);
    }

    let mut mac = Hmac::<Sha256>::new_from_slice(webhook_secret).expect("HMAC accepts any key");
    mac.update(body);
    mac.verify_slice(&expected).map_err(|_| SignatureError::Mismatch)
}

/// Compute the canonical `sha256=<hex>` signature for a given
/// `(webhook_secret, body)` pair.  Test helper used by the integration
/// suites to forge a valid signature for a synthetic webhook payload.
pub fn compute_signature(webhook_secret: &[u8], body: &[u8]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(webhook_secret).expect("HMAC accepts any key");
    mac.update(body);
    let bytes = mac.finalize().into_bytes();
    let mut hex = String::with_capacity("sha256=".len() + bytes.len() * 2);
    hex.push_str("sha256=");
    for b in bytes {
        hex.push_str(&format!("{b:02x}"));
    }
    hex
}

/// Lowercase-hex decoder.  Returns `None` on any non-hex byte or odd length.
fn hex_decode(input: &str) -> Option<Vec<u8>> {
    if !input.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(input.len() / 2);
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let hi = hex_nibble(bytes[i])?;
        let lo = hex_nibble(bytes[i + 1])?;
        out.push((hi << 4) | lo);
        i += 2;
    }
    Some(out)
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}
