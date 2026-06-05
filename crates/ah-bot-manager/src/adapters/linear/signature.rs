// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Linear webhook signature verification + IP-allowlist defense-in-depth.
//!
//! Linear signs every webhook delivery with HMAC-SHA256 of the raw
//! request body and publishes the hex digest in a `Linear-Signature`
//! header.  Replay protection is layered on top: the body itself
//! carries a `webhookTimestamp` field (Unix milliseconds) which the
//! verifier rejects when more than 5 minutes off the current clock.
//!
//! Linear additionally documents a small set of source IPs from which
//! deliveries originate.  M1 includes a defense-in-depth check
//! ([`verify_source_ip`]) that production wires up at the webhook
//! handler.  Tests bypass the IP check via the `bypass_for_tests`
//! flag so they don't need to spoof a source address.

use hmac::{Hmac, Mac};
use sha2::Sha256;
use std::net::IpAddr;

/// HTTP header carrying Linear's hex HMAC-SHA256 signature.
pub const LINEAR_SIGNATURE_HEADER: &str = "Linear-Signature";

/// Replay-window the verifier accepts on `webhookTimestamp`.  Five
/// minutes — mirrors Slack's pattern.
pub const REPLAY_WINDOW_MS: i64 = 5 * 60 * 1000;

/// Convenience alias (Unix seconds form of [`REPLAY_WINDOW_MS`]).
pub const REPLAY_WINDOW_SECS: i64 = REPLAY_WINDOW_MS / 1000;

/// Errors returned by [`verify_signature`] / [`verify_source_ip`].
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum SignatureError {
    /// The `Linear-Signature` header was absent.
    #[error("no signature header supplied")]
    NoHeader,
    /// The header was non-hex or wrong byte length.
    #[error("signature header malformed")]
    Malformed,
    /// `webhookTimestamp` outside the 5-minute replay window.
    #[error("signature timestamp outside replay window")]
    ReplayWindow,
    /// HMAC mismatch (body tampering or wrong secret).
    #[error("signature mismatch")]
    Mismatch,
    /// Source IP not in the documented Linear allowlist.
    #[error("source IP not in Linear allowlist")]
    IpNotAllowlisted,
}

/// Verify a Linear webhook signature.
///
/// * `secret`: bytes of the install's configured signing secret.
/// * `body`: raw bytes of the request body — Linear signs the verbatim
///   body, not a re-serialized form.
/// * `header`: value of the `Linear-Signature` header (hex digest).
/// * `webhook_timestamp_ms`: the `webhookTimestamp` field from the
///   parsed body (Unix milliseconds).  When the body parse fails the
///   caller should pass `0` so the replay check rejects.
/// * `now_unix_ms`: current Unix milliseconds.
pub fn verify_signature(
    secret: &[u8],
    body: &[u8],
    header: &str,
    webhook_timestamp_ms: i64,
    now_unix_ms: i64,
) -> Result<(), SignatureError> {
    if header.is_empty() {
        return Err(SignatureError::NoHeader);
    }
    let drift = now_unix_ms.saturating_sub(webhook_timestamp_ms).abs();
    if drift > REPLAY_WINDOW_MS {
        return Err(SignatureError::ReplayWindow);
    }
    let expected = hex_decode(header).ok_or(SignatureError::Malformed)?;
    if expected.len() != 32 {
        return Err(SignatureError::Malformed);
    }
    let mut mac = Hmac::<Sha256>::new_from_slice(secret).expect("HMAC accepts any key");
    mac.update(body);
    mac.verify_slice(&expected).map_err(|_| SignatureError::Mismatch)
}

/// Compute the canonical Linear signature header for a given
/// `(secret, body)` pair.  Test helper used to forge a valid signature.
pub fn compute_signature(secret: &[u8], body: &[u8]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret).expect("HMAC accepts any key");
    mac.update(body);
    let bytes = mac.finalize().into_bytes();
    let mut hex = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        hex.push_str(&format!("{b:02x}"));
    }
    hex
}

/// Linear's documented source IP CIDRs.  M1 hardcodes a small set;
/// M3 can refresh this list dynamically from Linear's published
/// endpoint when one is available.
///
/// These are example /32 addresses based on Linear's public webhook
/// origin documentation; the production list MUST be reconciled with
/// the vendor's current set during the M3 cutover.
pub fn linear_ips() -> &'static [&'static str] {
    &["35.231.147.226/32", "35.243.134.228/32", "34.140.253.14/32"]
}

/// Verify the request's source IP belongs to one of the
/// [`linear_ips`] CIDRs.
///
/// In test builds the check no-ops by default (set
/// `bypass_for_tests = false` to exercise the rejection path).  In
/// non-test builds the flag is ignored — production always verifies.
pub fn verify_source_ip(remote: IpAddr, bypass_for_tests: bool) -> Result<(), SignatureError> {
    if cfg!(test) && bypass_for_tests {
        return Ok(());
    }
    for cidr in linear_ips() {
        if ip_in_cidr(remote, cidr) {
            return Ok(());
        }
    }
    Err(SignatureError::IpNotAllowlisted)
}

/// Simple CIDR containment check — only `/32` for v4 and `/128` for
/// v6 are exercised in M1; the implementation handles arbitrary
/// prefixes for completeness.
fn ip_in_cidr(remote: IpAddr, cidr: &str) -> bool {
    let (addr_str, prefix_str) = match cidr.split_once('/') {
        Some((a, p)) => (a, p),
        None => (cidr, "32"),
    };
    let prefix: u8 = match prefix_str.parse() {
        Ok(p) => p,
        Err(_) => return false,
    };
    let cidr_ip: IpAddr = match addr_str.parse() {
        Ok(ip) => ip,
        Err(_) => return false,
    };
    match (remote, cidr_ip) {
        (IpAddr::V4(r), IpAddr::V4(c)) => {
            let r = u32::from(r);
            let c = u32::from(c);
            if prefix == 0 {
                return true;
            }
            if prefix > 32 {
                return false;
            }
            let mask = u32::MAX << (32 - prefix);
            (r & mask) == (c & mask)
        }
        (IpAddr::V6(r), IpAddr::V6(c)) => {
            let r = u128::from(r);
            let c = u128::from(c);
            if prefix == 0 {
                return true;
            }
            if prefix > 128 {
                return false;
            }
            let mask = u128::MAX << (128 - prefix);
            (r & mask) == (c & mask)
        }
        _ => false,
    }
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
