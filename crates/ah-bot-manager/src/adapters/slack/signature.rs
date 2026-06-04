// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Slack webhook signature verification.
//!
//! Per Slack's documentation
//! (<https://api.slack.com/authentication/verifying-requests-from-slack>):
//!
//! Slack signs every inbound HTTPS request to your Events API or
//! Interactivity endpoint with a header pair:
//!
//! ```text
//! X-Slack-Request-Timestamp: 1531420618
//! X-Slack-Signature:         v0=<hex hmac sha256>
//! ```
//!
//! The signed canonical string is `v0:<timestamp>:<raw body>`; the
//! shared secret is the app's signing secret (one per Slack app
//! installation).  Recipients MUST:
//!
//! 1. Reject signatures whose timestamp is more than 5 minutes off
//!    (defeats replay).
//! 2. Compute `HMAC-SHA256(signing_secret, "v0:" + timestamp + ":" + body)`
//!    and constant-time compare the resulting `v0=<hex>` against the
//!    inbound `X-Slack-Signature`.
//!
//! This module implements step 1 + step 2 in one entry point,
//! [`verify_signature`], so handler code does not get to skip either
//! check.
//!
//! No `slack-morphism` dependency: ~40 LOC, pure-Rust, runs on any
//! `tokio` runtime.

use hmac::{Hmac, Mac};
use sha2::Sha256;

/// HTTP header carrying the `v0=<hex>` signature.
pub const SLACK_SIGNATURE_HEADER: &str = "X-Slack-Signature";

/// HTTP header carrying the Unix-seconds request timestamp.
pub const SLACK_TIMESTAMP_HEADER: &str = "X-Slack-Request-Timestamp";

/// Replay-window the verifier enforces: 5 minutes either direction.
pub const SLACK_REPLAY_WINDOW_SECS: i64 = 5 * 60;

/// Errors returned by [`verify_signature`].
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum SignatureError {
    /// `X-Slack-Request-Timestamp` could not be parsed as a Unix-seconds integer.
    #[error("invalid timestamp header: {0}")]
    InvalidTimestamp(String),
    /// Timestamp is more than [`SLACK_REPLAY_WINDOW_SECS`] off from `now`.
    #[error("timestamp outside replay window (delta={delta_secs}s)")]
    TimestampOutsideWindow {
        /// Absolute difference between request timestamp and `now`, in seconds.
        delta_secs: i64,
    },
    /// `X-Slack-Signature` did not begin with the expected `v0=` prefix.
    #[error("signature header missing v0= prefix")]
    MissingVersionPrefix,
    /// `X-Slack-Signature` hex-decoded to an unexpected byte length.
    #[error("signature is malformed (not hex / wrong length)")]
    Malformed,
    /// HMAC mismatch — either body tampering or wrong signing secret.
    #[error("signature mismatch")]
    Mismatch,
}

/// Verify a Slack webhook signature against `body` + `timestamp` using
/// `signing_secret`.
///
/// * `signing_secret`: bytes of the app's signing secret (as displayed
///   in the Slack app config — a printable ASCII string).
/// * `timestamp_header`: value of `X-Slack-Request-Timestamp`.
/// * `body`: raw bytes of the request body (case-sensitive — must
///   match the exact bytes Slack signed, NOT a re-serialized form).
/// * `signature_header`: value of `X-Slack-Signature` (`"v0=<hex>"`).
/// * `now_unix_secs`: current Unix-seconds time (passed in so callers
///   can stub it in tests with the documented vector).
///
/// Returns `Ok(())` on success, [`SignatureError`] on any rejection.
/// The comparison itself uses `hmac::Mac::verify_slice`, which is
/// constant-time.
pub fn verify_signature(
    signing_secret: &[u8],
    timestamp_header: &str,
    body: &[u8],
    signature_header: &str,
    now_unix_secs: i64,
) -> Result<(), SignatureError> {
    // Step 1: parse + replay-window check.
    let ts: i64 = timestamp_header
        .parse()
        .map_err(|_| SignatureError::InvalidTimestamp(timestamp_header.to_string()))?;
    let delta = (now_unix_secs - ts).abs();
    if delta > SLACK_REPLAY_WINDOW_SECS {
        return Err(SignatureError::TimestampOutsideWindow { delta_secs: delta });
    }

    // Step 2: v0= prefix.
    let hex_part = signature_header
        .strip_prefix("v0=")
        .ok_or(SignatureError::MissingVersionPrefix)?;

    // Step 3: hex-decode the published HMAC.
    let expected = hex_decode(hex_part).ok_or(SignatureError::Malformed)?;
    if expected.len() != 32 {
        // SHA-256 always yields 32 bytes; anything else is malformed.
        return Err(SignatureError::Malformed);
    }

    // Step 4: compute the canonical HMAC and constant-time-compare.
    let mut mac = Hmac::<Sha256>::new_from_slice(signing_secret).expect("HMAC accepts any key");
    mac.update(b"v0:");
    mac.update(timestamp_header.as_bytes());
    mac.update(b":");
    mac.update(body);
    mac.verify_slice(&expected).map_err(|_| SignatureError::Mismatch)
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

/// Compute the canonical `v0=<hex>` signature for a given
/// `(signing_secret, timestamp, body)` triple.  Test helper used by the
/// integration suites to forge a valid signature for a synthetic
/// webhook payload.
pub fn compute_signature(signing_secret: &[u8], timestamp: &str, body: &[u8]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(signing_secret).expect("HMAC accepts any key");
    mac.update(b"v0:");
    mac.update(timestamp.as_bytes());
    mac.update(b":");
    mac.update(body);
    let bytes = mac.finalize().into_bytes();
    let mut hex = String::with_capacity(3 + bytes.len() * 2);
    hex.push_str("v0=");
    for b in bytes {
        hex.push_str(&format!("{b:02x}"));
    }
    hex
}
