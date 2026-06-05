// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! GitLab webhook signature verification — modern + legacy paths.
//!
//! GitLab supports two webhook authentication schemes:
//!
//! 1. **Modern (GitLab 17+)** — a `webhook-signature` header carries
//!    the form
//!
//!    ```text
//!    webhook-signature: t=<unix_ts>,v1=<hex_hmac>
//!    ```
//!
//!    where `v1=<hex_hmac>` is `HMAC-SHA256(secret, "t=<unix_ts>." + body)`.
//!    The signed payload includes a fresh timestamp so each delivery
//!    is unique; the verifier rejects timestamps more than 5 minutes
//!    off to defend against replay attacks.
//!
//! 2. **Legacy** — an `X-Gitlab-Token` header carries the shared
//!    secret verbatim.  Verification is a direct byte-compare.  No
//!    replay protection at this layer.
//!
//! The tenant configures one or the other per install
//! (`install_metadata.signature_scheme = "modern" | "legacy"`).
//! [`verify_signature`] accepts either and falls back per the
//! configured scheme.
//!
//! No GitLab SDK dependency; pure-Rust on the same `hmac` + `sha2`
//! stack the GitHub adapter uses.

use hmac::{Hmac, Mac};
use sha2::Sha256;

/// HTTP header carrying the modern `t=<unix_ts>,v1=<hex_hmac>` signature.
pub const GITLAB_SIGNATURE_HEADER: &str = "webhook-signature";

/// HTTP header carrying the legacy shared-secret token.
pub const GITLAB_LEGACY_TOKEN_HEADER: &str = "X-Gitlab-Token";

/// HTTP header carrying the canonical idempotency key.  GitLab assigns
/// a UUID to every webhook delivery and propagates it as `webhook-id`.
pub const GITLAB_DELIVERY_HEADER: &str = "webhook-id";

/// Replay-window the modern verifier accepts.  Mirrors Slack's 5-minute
/// window — old enough deliveries are rejected on the assumption that
/// they're replays.
pub const REPLAY_WINDOW_SECS: i64 = 5 * 60;

/// Errors returned by [`verify_signature`].
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum SignatureError {
    /// Neither the modern nor the legacy header was supplied.
    #[error("no signature header supplied")]
    NoHeader,
    /// The modern signature header was malformed (missing `t=` or `v1=`
    /// segment, malformed hex, wrong byte length).
    #[error("signature header malformed")]
    Malformed,
    /// The timestamp on a modern signature is older than the replay
    /// window allows.
    #[error("signature timestamp outside replay window")]
    ReplayWindow,
    /// HMAC mismatch — either body tampering or wrong secret.
    #[error("signature mismatch")]
    Mismatch,
    /// Shared-secret comparison failed (legacy path).
    #[error("legacy token mismatch")]
    LegacyMismatch,
}

/// Verify a GitLab webhook signature against `body` using `secret`.
///
/// * `secret`: bytes of the install's configured webhook secret.
/// * `body`: raw bytes of the request body — must match the exact
///   bytes GitLab signed, NOT a re-serialized form.
/// * `header_modern`: optional value of the `webhook-signature`
///   header (`"t=<unix_ts>,v1=<hex_hmac>"`).
/// * `header_legacy`: optional value of the `X-Gitlab-Token` header
///   (the shared secret verbatim).
/// * `now_unix_secs`: the current Unix-seconds clock — used for the
///   modern path's replay-window check.
///
/// Verification preference: when the modern header is present it is
/// verified first; on success returns `Ok(())`.  When absent, the
/// legacy path is tried.  When BOTH are absent, returns
/// [`SignatureError::NoHeader`].
pub fn verify_signature(
    secret: &[u8],
    body: &[u8],
    header_modern: Option<&str>,
    header_legacy: Option<&str>,
    now_unix_secs: i64,
) -> Result<(), SignatureError> {
    if let Some(modern) = header_modern.filter(|s| !s.is_empty()) {
        return verify_modern(secret, body, modern, now_unix_secs);
    }
    if let Some(legacy) = header_legacy.filter(|s| !s.is_empty()) {
        return verify_legacy(secret, legacy);
    }
    Err(SignatureError::NoHeader)
}

/// Verify the modern `webhook-signature: t=...,v1=...` form.
pub fn verify_modern(
    secret: &[u8],
    body: &[u8],
    header: &str,
    now_unix_secs: i64,
) -> Result<(), SignatureError> {
    let (ts_str, sig_hex) = parse_modern_header(header).ok_or(SignatureError::Malformed)?;
    let ts: i64 = ts_str.parse().map_err(|_| SignatureError::Malformed)?;
    let drift = now_unix_secs.saturating_sub(ts).abs();
    if drift > REPLAY_WINDOW_SECS {
        return Err(SignatureError::ReplayWindow);
    }
    let expected = hex_decode(sig_hex).ok_or(SignatureError::Malformed)?;
    if expected.len() != 32 {
        // SHA-256 always yields 32 bytes; anything else is malformed.
        return Err(SignatureError::Malformed);
    }
    let mut mac = Hmac::<Sha256>::new_from_slice(secret).expect("HMAC accepts any key");
    mac.update(b"t=");
    mac.update(ts_str.as_bytes());
    mac.update(b".");
    mac.update(body);
    mac.verify_slice(&expected).map_err(|_| SignatureError::Mismatch)
}

/// Verify the legacy `X-Gitlab-Token` shared-secret comparison.
pub fn verify_legacy(secret: &[u8], header: &str) -> Result<(), SignatureError> {
    if constant_time_eq(secret, header.as_bytes()) {
        Ok(())
    } else {
        Err(SignatureError::LegacyMismatch)
    }
}

/// Compute the canonical modern signature header for a given
/// `(secret, body, timestamp)`.  Test helper used by integration
/// suites to forge a valid signature.
pub fn compute_signature(secret: &[u8], body: &[u8], unix_ts: i64) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret).expect("HMAC accepts any key");
    let ts_str = unix_ts.to_string();
    mac.update(b"t=");
    mac.update(ts_str.as_bytes());
    mac.update(b".");
    mac.update(body);
    let bytes = mac.finalize().into_bytes();
    let mut hex = String::with_capacity(ts_str.len() + 8 + bytes.len() * 2);
    hex.push_str("t=");
    hex.push_str(&ts_str);
    hex.push_str(",v1=");
    for b in bytes {
        hex.push_str(&format!("{b:02x}"));
    }
    hex
}

fn parse_modern_header(header: &str) -> Option<(&str, &str)> {
    let mut ts: Option<&str> = None;
    let mut sig: Option<&str> = None;
    for part in header.split(',') {
        let part = part.trim();
        if let Some(rest) = part.strip_prefix("t=") {
            ts = Some(rest);
        } else if let Some(rest) = part.strip_prefix("v1=") {
            sig = Some(rest);
        }
    }
    match (ts, sig) {
        (Some(t), Some(s)) if !t.is_empty() && !s.is_empty() => Some((t, s)),
        _ => None,
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff: u8 = 0;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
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
