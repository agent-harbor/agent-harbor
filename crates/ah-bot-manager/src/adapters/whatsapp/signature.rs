// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! WhatsApp Cloud API webhook signature verification.
//!
//! Per Meta's documentation
//! (<https://developers.facebook.com/docs/graph-api/webhooks/getting-started>):
//!
//! Meta signs every inbound webhook with an HMAC-SHA256 digest of the
//! raw request body, keyed by the App's "App Secret" (configured on the
//! Meta App dashboard).  The signature is published as a single header:
//!
//! ```text
//! X-Hub-Signature-256: sha256=<hex>
//! ```
//!
//! This is byte-for-byte identical to GitHub's `X-Hub-Signature-256`
//! scheme (Meta inherited it from the original Facebook Graph API
//! webhooks design that pre-dates GitHub's own adoption), so the
//! verifier here is a thin wrapper over the same `hmac` + `sha2`
//! crates that the GitHub adapter uses.  Replay protection is handled
//! at a higher layer by the `wamid` deduplication in
//! [`crate::webhook_deliveries`].

use hmac::{Hmac, Mac};
use sha2::Sha256;

/// HTTP header carrying the `sha256=<hex>` signature.
pub const WHATSAPP_SIGNATURE_HEADER: &str = "X-Hub-Signature-256";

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
    /// HMAC mismatch — either body tampering or wrong app secret.
    #[error("signature mismatch")]
    Mismatch,
}

/// Verify a WhatsApp Cloud API webhook signature against `body` using
/// the install's App Secret.
///
/// * `app_secret`: bytes of the App's secret (configured on the Meta
///   App dashboard, stored on the `chat_org_installs` row under
///   `install_metadata.app_secret`).
/// * `body`: raw bytes of the request body (case-sensitive — must
///   match the exact bytes Meta signed, NOT a re-serialized form).
/// * `signature_header`: value of `X-Hub-Signature-256`
///   (`"sha256=<hex>"`).
///
/// Returns `Ok(())` on success, [`SignatureError`] on any rejection.
/// The comparison itself uses `hmac::Mac::verify_slice`, which is
/// constant-time.
pub fn verify_signature(
    app_secret: &[u8],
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

    let mut mac = Hmac::<Sha256>::new_from_slice(app_secret).expect("HMAC accepts any key");
    mac.update(body);
    mac.verify_slice(&expected).map_err(|_| SignatureError::Mismatch)
}

/// Compute the canonical `sha256=<hex>` signature for a given
/// `(app_secret, body)` pair.  Test helper used by the integration
/// suites to forge a valid signature for a synthetic webhook payload.
pub fn compute_signature(app_secret: &[u8], body: &[u8]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(app_secret).expect("HMAC accepts any key");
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
