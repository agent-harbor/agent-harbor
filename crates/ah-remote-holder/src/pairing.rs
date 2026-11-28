// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Pairing a client's device-bound key with a remote holder, confirmed by a
//! short code shown on both screens.
//!
//! `specs/Sensitive-Data-Sources.md` § "Remote key holders": the client has a
//! device-bound signing key (here an Ed25519 [`ah_vault_crypto::sign`] key) and
//! the holder has an identity key. To pair, the two exchange their public keys
//! and a fresh pairing nonce the holder mints, and *each side independently*
//! derives a short numeric code from that shared material. The user compares
//! the two codes; if they match, the holder records the client's device key as
//! paired. Because the code is a function of **both** sides' public keys and
//! the nonce, a man-in-the-middle that substituted either key would make the
//! two codes diverge, which is exactly what the human comparison catches.
//!
//! The derivation is deterministic HMAC-SHA256 over the two public keys and the
//! nonce, so it is reproducible on both sides and testable byte-for-byte.

use crate::device::DeviceKey;
use hmac::{Hmac, Mac};
use sha2::Sha256;

/// Number of decimal digits in a pairing short code.
pub const SHORT_CODE_DIGITS: u32 = 6;

/// Length in bytes of a pairing nonce.
pub const PAIRING_NONCE_LEN: usize = 32;

/// Domain-separation key for the short-code HMAC, so the code can never
/// collide with another HMAC this project computes under the same bytes.
const SHORT_CODE_DOMAIN: &[u8] = b"AH/holder/pairing/short-code/v1";

/// Derive the pairing short code from both sides' material.
///
/// `holder_identity_pub` and `client_device_pub` are the two Ed25519 public
/// keys (32 bytes each); `nonce` is the holder-minted pairing nonce. The code
/// is the first four bytes of `HMAC-SHA256(SHORT_CODE_DOMAIN, holder_pub ||
/// client_pub || nonce)` read big-endian, reduced modulo `10^SHORT_CODE_DIGITS`
/// and zero-padded. Both the client and the holder call this with the same
/// inputs and must obtain the same string.
pub fn short_code(
    holder_identity_pub: &[u8; 32],
    client_device_pub: &[u8; 32],
    nonce: &[u8; PAIRING_NONCE_LEN],
) -> String {
    // HMAC accepts a key of any length, so keying it with the fixed domain
    // string cannot fail.
    let mut mac = <Hmac<Sha256>>::new_from_slice(SHORT_CODE_DOMAIN)
        .unwrap_or_else(|_| unreachable!("HMAC takes a key of any length"));
    mac.update(holder_identity_pub);
    mac.update(client_device_pub);
    mac.update(nonce);
    let tag = mac.finalize().into_bytes();

    let raw = u32::from_be_bytes([tag[0], tag[1], tag[2], tag[3]]);
    let modulus = 10u32.pow(SHORT_CODE_DIGITS);
    format!(
        "{:0width$}",
        raw % modulus,
        width = SHORT_CODE_DIGITS as usize
    )
}

/// A pairing offer the holder mints for one client. It carries everything the
/// short code is derived from, so the holder can show its own code and later
/// commit the pairing after the human confirms the two codes match.
#[derive(Clone)]
pub struct PairingOffer {
    pub(crate) holder_identity_pub: [u8; 32],
    pub(crate) client_device_pub: [u8; 32],
    pub(crate) nonce: [u8; PAIRING_NONCE_LEN],
}

impl PairingOffer {
    /// The holder-minted pairing nonce, which the client needs to derive its
    /// own copy of the short code.
    pub fn nonce(&self) -> &[u8; PAIRING_NONCE_LEN] {
        &self.nonce
    }

    /// The holder's identity public key, shown to the client so it can derive
    /// the same code.
    pub fn holder_identity_pub(&self) -> &[u8; 32] {
        &self.holder_identity_pub
    }

    /// The short code the holder shows on its screen.
    pub fn short_code(&self) -> String {
        short_code(
            &self.holder_identity_pub,
            &self.client_device_pub,
            &self.nonce,
        )
    }
}

/// A client's view of a pairing in progress: it knows its own device key, the
/// holder's identity public key and the nonce, so it can compute the code the
/// user compares against the holder's screen.
pub struct ClientPairing<'a> {
    device: &'a DeviceKey,
    holder_identity_pub: [u8; 32],
    nonce: [u8; PAIRING_NONCE_LEN],
}

impl<'a> ClientPairing<'a> {
    /// Build the client's view of a pairing from the holder's offer material.
    pub fn new(
        device: &'a DeviceKey,
        holder_identity_pub: [u8; 32],
        nonce: [u8; PAIRING_NONCE_LEN],
    ) -> Self {
        Self {
            device,
            holder_identity_pub,
            nonce,
        }
    }

    /// The short code the client shows on its screen.
    pub fn short_code(&self) -> String {
        short_code(
            &self.holder_identity_pub,
            &self.device.device_pub(),
            &self.nonce,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_code_is_six_digits_and_depends_on_all_inputs() {
        let holder = [1u8; 32];
        let client = [2u8; 32];
        let nonce = [3u8; PAIRING_NONCE_LEN];

        let code = short_code(&holder, &client, &nonce);
        assert_eq!(code.len(), SHORT_CODE_DIGITS as usize);
        assert!(code.chars().all(|c| c.is_ascii_digit()));

        // Changing any input changes the code (with overwhelming probability).
        let mut other_nonce = nonce;
        other_nonce[0] ^= 0x01;
        assert_ne!(code, short_code(&holder, &client, &other_nonce));
        let mut other_client = client;
        other_client[0] ^= 0x01;
        assert_ne!(code, short_code(&holder, &other_client, &nonce));
        let mut other_holder = holder;
        other_holder[0] ^= 0x01;
        assert_ne!(code, short_code(&other_holder, &client, &nonce));
    }
}
