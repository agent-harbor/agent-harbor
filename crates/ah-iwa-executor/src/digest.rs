// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// cspell:ignore abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq abcdefghbcdefghicdefghijdefghijkefghijklfghijklmghijklmnhijklmnoijklmnopjklmnopqklmnopqrlmnopqrsmnopqrstnopqrstu multiblock swbn

//! SHA-256 and SHA-512, and the published vectors that arbitrate them.
//!
//! # Why a module for two one-line wrappers
//!
//! Because of what happened the last time. M22 shipped a SHA-1 multi-block loop
//! checked against **itself** — `sha1(&long) == sha1(&long)` — inside a test
//! whose doc comment promised an external arbiter. The implementation here is
//! RustCrypto's `sha2`, so the risk is not the compression function; it is the
//! same shape one level out, a *wrapper* whose only check is a round trip, and
//! a crate swapped for another that is subtly different.
//!
//! So both digests are pinned against FIPS 180-4 / RFC 6234 vectors, and the
//! set includes a **multi-block** message (112 bytes, two 512-bit blocks for
//! SHA-256) precisely because a single-block vector cannot distinguish a
//! working block loop from one that processes only the first block. The
//! one-million-`a` vector is here for the same reason at a different scale.

use sha2::{Digest, Sha256, Sha512};

/// SHA-256 of `bytes`.
///
/// This is the **measurement** for a release: `sha256(canonical .swbn bytes)`,
/// which is also the digest inside the CID. One function, so the measurement
/// and the locator cannot be computed by two different routines that disagree.
pub fn sha256(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

/// SHA-512 of `bytes`.
///
/// Used by the Signed Web Bundle integrity block, whose `data-to-be-signed`
/// begins with the SHA-512 of the web bundle. SHA-512 rather than SHA-256
/// because the format says so; the measurement is separately SHA-256 because
/// *that* is what the deliverable says, and the two are deliberately not
/// conflated.
pub fn sha512(bytes: &[u8]) -> [u8; 64] {
    Sha512::digest(bytes).into()
}

/// Lowercase hex of `bytes`.
pub fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(char::from_digit(u32::from(byte >> 4), 16).expect("a nibble is a hex digit"));
        out.push(char::from_digit(u32::from(byte & 0x0f), 16).expect("a nibble is a hex digit"));
    }
    out
}

/// FIPS 180-4 / RFC 6234 vectors for SHA-256, as `(message, hex digest)`.
///
/// The message is given as a `(repeat, text)` pair so the million-`a` vector is
/// expressed the way the standard expresses it rather than as a literal.
pub const SHA256_VECTORS: &[(usize, &str, &str)] = &[
    (
        1,
        "",
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
    ),
    (
        1,
        "abc",
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
    ),
    (
        1,
        "abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq",
        "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1",
    ),
    // 112 bytes: TWO 512-bit blocks. The vector that distinguishes a working
    // block loop from one that hashes only the first block.
    (
        1,
        "abcdefghbcdefghicdefghijdefghijkefghijklfghijklmghijklmnhijklmnoijklmnopjklmnopqklmnopqrlmnopqrsmnopqrstnopqrstu",
        "cf5b16a778af8380036ce59e7b0492370b249b11e8f07a51afac45037afee9d1",
    ),
    // One million 'a': 15 625 blocks.
    (
        1_000_000,
        "a",
        "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0",
    ),
];

/// FIPS 180-4 / RFC 6234 vectors for SHA-512.
pub const SHA512_VECTORS: &[(usize, &str, &str)] = &[
    (
        1,
        "",
        "cf83e1357eefb8bdf1542850d66d8007d620e4050b5715dc83f4a921d36ce9ce47d0d13c5d85f2b0ff8318d2877eec2f63b931bd47417a81a538327af927da3e",
    ),
    (
        1,
        "abc",
        "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f",
    ),
    // 112 bytes is ONE 1024-bit block for SHA-512, so this is the single-block
    // case; the million-'a' vector below is the multi-block one.
    (
        1,
        "abcdefghbcdefghicdefghijdefghijkefghijklfghijklmghijklmnhijklmnoijklmnopjklmnopqklmnopqrlmnopqrsmnopqrstnopqrstu",
        "8e959b75dae313da8cf4f72814fc143f8f7779c6eb9f7fa17299aeadb6889018501d289e4900f7e4331b99dec4b5433ac7d329eeb6dd26545e96e55b874be909",
    ),
    (
        1_000_000,
        "a",
        "e718483d0ce769644e2e42c7bc15b4638e1f98b13b2044285632a803afa973ebde0ff244877ea60a4cb0432ce577c31beb009c5c2c49aa2e4eadb217ad8cc09b",
    ),
];

#[cfg(test)]
mod tests {
    use super::*;

    /// Both digests against the published vectors, with the multi-block cases
    /// identified by their block counts so the table cannot lose the one row
    /// that matters.
    #[test]
    fn the_digests_agree_with_fips_180_4() {
        assert_eq!(SHA256_VECTORS.len(), 5);
        assert_eq!(SHA512_VECTORS.len(), 4);
        let mut sha256_multiblock = 0usize;
        for (repeat, text, expected) in SHA256_VECTORS {
            let message = text.repeat(*repeat);
            assert_eq!(
                hex(&sha256(message.as_bytes())),
                *expected,
                "SHA-256 of {} byte(s) must match the published vector",
                message.len()
            );
            // A 512-bit block with the 1+8 byte minimum padding means any
            // message of 56 bytes or more spans at least two blocks.
            if message.len() >= 56 {
                sha256_multiblock += 1;
            }
        }
        assert_eq!(
            sha256_multiblock, 3,
            "the SHA-256 table must carry at least one multi-block vector; three do"
        );
        let mut sha512_multiblock = 0usize;
        for (repeat, text, expected) in SHA512_VECTORS {
            let message = text.repeat(*repeat);
            assert_eq!(
                hex(&sha512(message.as_bytes())),
                *expected,
                "SHA-512 of {} byte(s) must match the published vector",
                message.len()
            );
            // A 1024-bit block with 1+16 bytes of minimum padding: 112 bytes or
            // more spans two blocks.
            if message.len() >= 112 {
                sha512_multiblock += 1;
            }
        }
        assert_eq!(sha512_multiblock, 2);
    }

    /// Hex is its own small instrument, so it is calibrated against a value
    /// whose answer is known independently of this crate: the SHA-256 of the
    /// empty string, which the table above carries and which is also one of the
    /// most widely republished constants in cryptography.
    #[test]
    fn the_hex_formatter_is_calibrated() {
        assert_eq!(hex(&[]), "");
        assert_eq!(hex(&[0x00]), "00");
        assert_eq!(hex(&[0xff]), "ff");
        assert_eq!(hex(&[0x0a, 0xb0]), "0ab0");
        assert_eq!(hex(&(0..=255u8).collect::<Vec<_>>()).len(), 512);
        assert_eq!(
            hex(&sha256(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }
}
