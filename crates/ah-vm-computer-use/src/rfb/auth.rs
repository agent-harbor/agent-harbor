// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! RFB **VNC-Authentication** (security type `2`).
//!
//! The scheme is single-DES in ECB mode with an RFB-specific twist: the DES key
//! is the (≤8-byte, zero-padded) password with the **bit order of every byte
//! reversed**. This quirk originates from the AT&T reference implementation,
//! which fed the key bytes to its DES core least-significant-bit first; every
//! conforming VNC client/server reproduces it (RFC 6143 §7.2.2).
//!
//! The server sends a 16-byte challenge; the client returns the challenge
//! encrypted as **two independent 8-byte ECB blocks** (no chaining).
//!
//! We use RustCrypto's `des` for the vetted, known-answer-tested cipher core
//! rather than hand-rolling the S-boxes; [`des_ecb_encrypt_block`] is validated
//! against the canonical FIPS-81 DES vector and [`vnc_auth_response`] against a
//! VNC-auth vector cross-computed with `openssl enc -des-ecb` (see tests).

use cipher::generic_array::GenericArray;
use cipher::{BlockEncrypt, KeyInit};
use des::Des;

/// Length of the VNC-Auth challenge and response, in bytes.
pub const CHALLENGE_LEN: usize = 16;

/// Reverse the bit order within each byte of the (zero-padded, ≤8-byte)
/// password to form the DES key, per the RFB VNC-Auth quirk.
fn key_from_password(password: &[u8]) -> [u8; 8] {
    let mut key = [0u8; 8];
    for (dst, src) in key.iter_mut().zip(password.iter().chain(std::iter::repeat(&0))) {
        *dst = src.reverse_bits();
    }
    key
}

/// Encrypt a single 8-byte block with raw single-DES/ECB using `key` verbatim
/// (no bit-reversal). Exists to drive the FIPS known-answer test that pins the
/// cipher core independently of the RFB bit-reversal.
#[cfg(test)]
fn des_ecb_encrypt_block(key: &[u8; 8], block: &[u8; 8]) -> [u8; 8] {
    let cipher = Des::new(GenericArray::from_slice(key));
    let mut b = *GenericArray::from_slice(block);
    cipher.encrypt_block(&mut b);
    let mut out = [0u8; 8];
    out.copy_from_slice(&b);
    out
}

/// Compute the 16-byte VNC-Authentication response for a server `challenge`.
///
/// The DES key is derived from `password` by truncating/zero-padding to 8 bytes
/// and reversing the bits of each byte; the challenge is then encrypted as two
/// independent ECB blocks.
pub fn vnc_auth_response(password: &[u8], challenge: &[u8; CHALLENGE_LEN]) -> [u8; CHALLENGE_LEN] {
    let key = key_from_password(password);
    let cipher = Des::new(GenericArray::from_slice(&key));

    let mut response = [0u8; CHALLENGE_LEN];
    for (chunk_in, chunk_out) in challenge.chunks_exact(8).zip(response.chunks_exact_mut(8)) {
        let mut block = *GenericArray::<u8, cipher::consts::U8>::from_slice(chunk_in);
        cipher.encrypt_block(&mut block);
        chunk_out.copy_from_slice(&block);
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mirror_bits_known_pairs() {
        // reverse_bits is the RFB key transform; pin a few explicit pairs.
        assert_eq!(0x01u8.reverse_bits(), 0x80);
        assert_eq!(0x80u8.reverse_bits(), 0x01);
        assert_eq!(0x0Fu8.reverse_bits(), 0xF0);
        assert_eq!(0xA5u8.reverse_bits(), 0xA5); // palindromic bit pattern
        // "pas5word" mirrors to the key openssl was fed (see below).
        assert_eq!(
            &key_from_password(b"pas5word"),
            b"\x0e\x86\xce\xac\xee\xf6\x4e\x26"
        );
    }

    #[test]
    fn short_password_is_zero_padded() {
        assert_eq!(
            key_from_password(b"ab"),
            [b'a'.reverse_bits(), b'b'.reverse_bits(), 0, 0, 0, 0, 0, 0]
        );
    }

    #[test]
    fn long_password_truncated_to_eight() {
        // Only the first 8 bytes participate.
        let k = key_from_password(b"123456789");
        assert_eq!(k, key_from_password(b"12345678"));
    }

    #[test]
    fn des_core_matches_fips81_known_answer() {
        // Canonical FIPS-81 / textbook single-DES vector:
        //   key        133457799BBCDFF1
        //   plaintext  0123456789ABCDEF
        //   ciphertext 85E813540F0AB405
        let key = [0x13, 0x34, 0x57, 0x79, 0x9B, 0xBC, 0xDF, 0xF1];
        let pt = [0x01, 0x23, 0x45, 0x67, 0x89, 0xAB, 0xCD, 0xEF];
        let ct = des_ecb_encrypt_block(&key, &pt);
        assert_eq!(ct, [0x85, 0xE8, 0x13, 0x54, 0x0F, 0x0A, 0xB4, 0x05]);
    }

    #[test]
    fn vnc_auth_response_matches_openssl_golden() {
        // Cross-tool known-answer computed independently with:
        //   KEY=0e86ceaceef64e26   # bits of each byte of "pas5word" reversed
        //   printf 000102..0f | openssl enc -des-ecb -K $KEY -nopad \
        //                              -provider legacy -provider default
        //   => a454233efd72f1dbf952fe2f59865362
        let password = b"pas5word";
        let mut challenge = [0u8; CHALLENGE_LEN];
        for (i, b) in challenge.iter_mut().enumerate() {
            *b = i as u8; // 00 01 02 .. 0f
        }
        let resp = vnc_auth_response(password, &challenge);
        assert_eq!(
            resp,
            [
                0xa4, 0x54, 0x23, 0x3e, 0xfd, 0x72, 0xf1, 0xdb, 0xf9, 0x52, 0xfe, 0x2f, 0x59, 0x86,
                0x53, 0x62,
            ]
        );
    }

    #[test]
    fn two_blocks_are_independent_ecb() {
        // A 16-byte challenge whose halves are identical must yield identical
        // response halves under ECB (proves no CBC-style chaining crept in).
        let password = b"secret";
        let half = [0xDE, 0xAD, 0xBE, 0xEF, 0x00, 0x11, 0x22, 0x33];
        let mut challenge = [0u8; CHALLENGE_LEN];
        challenge[..8].copy_from_slice(&half);
        challenge[8..].copy_from_slice(&half);
        let resp = vnc_auth_response(password, &challenge);
        assert_eq!(&resp[..8], &resp[8..]);
    }
}
