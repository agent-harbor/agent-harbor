// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The pairing code (`specs/Voice-Apps.md` § "Pairing and signed requests",
//! step 3).
//!
//! The endpoint and the hub each derive the same 6-digit code from the
//! endpoint's public key, both nonces and the pairing id. The endpoint shows
//! it (or reads it out); the user types it on a trusted device, and the hub
//! pairs only on a match. A device the user cannot see derives a different
//! code, because its key differs, so typing the code binds the pairing to the
//! device in front of the user.
//!
//! The code is `HMAC-SHA256(key = LABEL, message)`, where the message is each
//! field length-prefixed (so no two field splits collide), read as a
//! big-endian `u32` from its first four bytes and reduced to 6 digits. The
//! reduction's bias (2^32 mod 10^6) is under 0.03 %, irrelevant to a code
//! that allows three tries.

use hmac::{Hmac, Mac};
use sha2::Sha256;

/// The HMAC key that separates this code from every other HMAC the product
/// computes.
pub const LABEL: &[u8] = b"AH/voice-endpoint/pairing/code/v1";

/// Digits in a pairing code.
pub const DIGITS: usize = 6;

/// The pairing code for an endpoint key, the endpoint's nonce, the hub's
/// nonce and the pairing id, as 6 decimal digits (leading zeros kept).
pub fn pairing_code(
    device_key: &[u8; 32],
    endpoint_nonce: &[u8; 32],
    hub_nonce: &[u8; 32],
    pairing_id: &str,
) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(LABEL).expect("HMAC takes a key of any length");
    for field in [
        &device_key[..],
        &endpoint_nonce[..],
        &hub_nonce[..],
        pairing_id.as_bytes(),
    ] {
        mac.update(&(field.len() as u64).to_be_bytes());
        mac.update(field);
    }
    let digest = mac.finalize().into_bytes();
    let n = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]) % 1_000_000;
    format!("{n:0width$}", width = DIGITS)
}

/// Whether `typed` is `expected`, ignoring spaces the user may type between
/// the digits. Compared in constant time over the digits.
pub fn code_matches(expected: &str, typed: &str) -> bool {
    let typed: String = typed.chars().filter(|c| !c.is_whitespace()).collect();
    if typed.len() != expected.len() {
        return false;
    }
    typed.bytes().zip(expected.bytes()).fold(0u8, |acc, (a, b)| acc | (a ^ b)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    const K: [u8; 32] = [1; 32];
    const E: [u8; 32] = [2; 32];
    const H: [u8; 32] = [3; 32];

    #[test]
    fn code_is_six_digits_and_deterministic() {
        let c = pairing_code(&K, &E, &H, "p-1");
        assert_eq!(c.len(), DIGITS);
        assert!(c.chars().all(|ch| ch.is_ascii_digit()));
        assert_eq!(c, pairing_code(&K, &E, &H, "p-1"));
    }

    #[test]
    fn every_input_changes_the_code() {
        let base = pairing_code(&K, &E, &H, "p-1");
        assert_ne!(base, pairing_code(&[9; 32], &E, &H, "p-1"));
        assert_ne!(base, pairing_code(&K, &[9; 32], &H, "p-1"));
        assert_ne!(base, pairing_code(&K, &E, &[9; 32], "p-1"));
        assert_ne!(base, pairing_code(&K, &E, &H, "p-2"));
    }

    #[test]
    fn known_vector() {
        // Pins the derivation (label, length prefixes, reduction) so the
        // endpoint and the hub can never drift apart unnoticed.
        assert_eq!(pairing_code(&K, &E, &H, "p-1"), KNOWN_VECTOR);
    }

    // Computed independently (Python hmac) from the derivation above.
    const KNOWN_VECTOR: &str = "142801";

    #[test]
    fn typed_code_matching() {
        assert!(code_matches("012345", "012345"));
        assert!(code_matches("012345", " 012 345 "));
        assert!(!code_matches("012345", "012346"));
        assert!(!code_matches("012345", "01234"));
        assert!(!code_matches("012345", "0123456"));
    }
}
