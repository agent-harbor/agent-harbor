// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Key-committing authenticated encryption (AEAD) layer.
//!
//! ## Why a commitment tag?
//!
//! ChaCha20-Poly1305 and AES-GCM are **not key-committing**: an attacker who
//! controls keys can craft a single ciphertext that decrypts *validly* (the
//! Poly1305 / GHASH tag verifies) under two different keys. This is the
//! "invisible salamanders" result and underlies partitioning-oracle attacks.
//! In a multi-recipient secrets manager — where many keys exist and an attacker
//! may influence which key is tried — non-committing AEAD is dangerous.
//!
//! We therefore bind every ciphertext to its key with an explicit
//! **HKDF-SHA-256-derived commitment tag**: `commit = HKDF(salt = nonce,
//! ikm = key, info = "AH/vault/commit/v1")`. The tag is stored in the header
//! and recomputed-and-compared (in constant time) *before* AEAD decryption.
//! Because the tag is a collision-resistant function of the full key, no second
//! key can produce the same tag, so a key-substituted ciphertext is rejected.
//!
//! ## Wire format
//!
//! ```text
//! ┌────────┬──────────┬─────────┬──────────────┬───────────────┬──────────────────────┐
//! │ MAGIC  │ FORMAT   │ ALG_ID  │ NONCE        │ COMMIT_TAG    │ AEAD_CT (ct||poly_tag) │
//! │ 2 B    │ 1 B      │ 1 B     │ 24 or 12 B   │ 32 B          │ variable               │
//! └────────┴──────────┴─────────┴──────────────┴───────────────┴──────────────────────┘
//! ```
//!
//! - `MAGIC`  = `b"AV"` (Agent-harbor Vault).
//! - `FORMAT` selects what the caller's part of the associated data is
//!   ([`WireFormat`]):
//!   - `0x01` = generic: the caller's own associated data ([`seal`] / [`open`]).
//!     Key wraps, the chat history store and the other users of this layer use
//!     it, and so does a vault object sealed in format 1, which binds only a
//!     constant tag.
//!   - `0x02` = a format-2 vault object: the associated data is an
//!     [object binding](crate::binding) encoding (vault id, object id, version,
//!     tombstone flag). Only [`crate::envelope`]'s object functions produce and
//!     open it, so no caller can put arbitrary associated data under `0x02`.
//! - `ALG_ID` selects the AEAD backend and thus the nonce length:
//!   - `0x01` = XChaCha20-Poly1305 (24-byte nonce) — default.
//!   - `0x02` = AES-256-GCM (12-byte nonce) — alternate.
//! - `NONCE` is freshly random per seal.
//! - `COMMIT_TAG` is the 32-byte HKDF commitment tag.
//! - `AEAD_CT` is the backend ciphertext including its own 16-byte auth tag.
//!
//! The entire header (`MAGIC..=COMMIT_TAG`) is fed to the AEAD as **associated
//! data**, so the format, algorithm id, nonce, and commitment tag are all
//! authenticated by the AEAD as well — a defence-in-depth against header
//! tampering, algorithm-confusion, and turning a format-2 blob back into
//! format 1. The caller's associated data follows the header, after its `u64`
//! big-endian length.
//!
//! References:
//! - XChaCha20-Poly1305 (libsodium): <https://doc.libsodium.org/secret-key_cryptography/aead/chacha20-poly1305/xchacha20-poly1305_construction>
//! - Key commitment / invisible salamanders: Albertini et al., "How to Abuse and Fix Authenticated Encryption Without Key Commitment", USENIX Security 2022 <https://www.usenix.org/conference/usenixsecurity22/presentation/albertini>
//! - Partitioning oracles: Len, Grubbs, Ristenpart, USENIX Security 2021 <https://www.usenix.org/conference/usenixsecurity21/presentation/len>

use crate::error::{CryptoError, Result};
use crate::hkdf_util::{INFO_COMMIT, hkdf_sha256};
use crate::key::SymmetricKey;
// Both backends re-export the same `aead` crate traits; importing `Aead` and
// `KeyInit` once brings the `encrypt`/`decrypt`/`new` methods into scope for
// both cipher types.
use aes_gcm::Aes256Gcm;
use aes_gcm::aead::{Aead, KeyInit};
use chacha20poly1305::XChaCha20Poly1305;
use rand_core::{OsRng, RngCore};

const MAGIC: [u8; 2] = *b"AV";
const COMMIT_LEN: usize = 32;

/// The wire format of a blob, serialized as its `FORMAT` header byte.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum WireFormat {
    /// `0x01`: the associated data is the caller's own. Also the format of a
    /// vault object sealed in format 1, which binds no object labels.
    Generic,
    /// `0x02`: a format-2 vault object, whose associated data is an
    /// [object binding](crate::binding) encoding.
    ObjectBound,
}

impl WireFormat {
    fn byte(self) -> u8 {
        match self {
            WireFormat::Generic => 0x01,
            WireFormat::ObjectBound => 0x02,
        }
    }

    fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            0x01 => Some(WireFormat::Generic),
            0x02 => Some(WireFormat::ObjectBound),
            _ => None,
        }
    }
}

/// Read the wire format from a blob's header without opening it.
///
/// The `FORMAT` byte is authenticated only when the blob is opened, so this
/// is for routing (which opener to use, whether a vault object still needs
/// migration), never a security decision on its own.
pub fn wire_format(blob: &[u8]) -> Result<WireFormat> {
    if blob.len() < 4 {
        return Err(CryptoError::MalformedInput("blob too short for header"));
    }
    if blob[0..2] != MAGIC {
        return Err(CryptoError::MalformedInput("bad magic"));
    }
    WireFormat::from_byte(blob[2]).ok_or(CryptoError::MalformedInput("unsupported wire format"))
}

/// The AEAD backend a blob was sealed with, read from its header.
pub(crate) fn blob_alg(blob: &[u8]) -> Result<AeadAlg> {
    wire_format(blob)?;
    AeadAlg::from_id(blob[3])
}

/// AEAD backend selector, serialized as the `ALG_ID` byte in the header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AeadAlg {
    /// XChaCha20-Poly1305 with a 192-bit (24-byte) random nonce. Default.
    XChaCha20Poly1305,
    /// AES-256-GCM with a 96-bit (12-byte) random nonce. Hardware-accelerated alternate.
    Aes256Gcm,
}

impl AeadAlg {
    fn id(self) -> u8 {
        match self {
            AeadAlg::XChaCha20Poly1305 => 0x01,
            AeadAlg::Aes256Gcm => 0x02,
        }
    }

    fn from_id(id: u8) -> Result<Self> {
        match id {
            0x01 => Ok(AeadAlg::XChaCha20Poly1305),
            0x02 => Ok(AeadAlg::Aes256Gcm),
            other => Err(CryptoError::UnsupportedAlgorithm(other)),
        }
    }

    fn nonce_len(self) -> usize {
        match self {
            AeadAlg::XChaCha20Poly1305 => 24,
            AeadAlg::Aes256Gcm => 12,
        }
    }
}

/// Derive the 32-byte HKDF commitment tag binding `key` to `nonce`.
///
/// `commit = HKDF-SHA-256(salt = nonce, ikm = key, info = "AH/vault/commit/v1")`.
/// Using the nonce as salt ties the commitment to this particular ciphertext as
/// well as to the key.
fn commitment_tag(key: &SymmetricKey, nonce: &[u8]) -> Result<[u8; COMMIT_LEN]> {
    hkdf_sha256::<COMMIT_LEN>(nonce, key.as_bytes(), INFO_COMMIT)
}

/// Constant-time equality for the commitment tag comparison.
fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn header_len(alg: AeadAlg) -> usize {
    // MAGIC(2) + FORMAT(1) + ALG_ID(1) + NONCE + COMMIT(32)
    2 + 1 + 1 + alg.nonce_len() + COMMIT_LEN
}

/// Seal `plaintext` under `key` with `aad` (additional authenticated data),
/// using the chosen AEAD backend. Returns the full self-describing blob
/// (header || commitment tag || AEAD ciphertext).
///
/// A fresh random nonce is generated for every call, so callers never need to
/// manage nonces. With XChaCha20's 192-bit nonce, random nonces have negligible
/// collision risk; AES-GCM's 96-bit nonce is acceptable here because each DEK
/// encrypts a single small object (per-secret keys), not a high-volume stream.
pub fn seal(alg: AeadAlg, key: &SymmetricKey, plaintext: &[u8], aad: &[u8]) -> Result<Vec<u8>> {
    seal_as(WireFormat::Generic, alg, key, plaintext, aad)
}

/// [`seal`] in the given wire format. Crate-private: a
/// [`WireFormat::ObjectBound`] blob is sealed only by [`crate::envelope`]'s
/// object functions, with an object binding encoding as `aad`.
pub(crate) fn seal_as(
    format: WireFormat,
    alg: AeadAlg,
    key: &SymmetricKey,
    plaintext: &[u8],
    aad: &[u8],
) -> Result<Vec<u8>> {
    let mut nonce = vec![0u8; alg.nonce_len()];
    OsRng.fill_bytes(&mut nonce);

    let commit = commitment_tag(key, &nonce)?;

    // Build the header that becomes the AEAD's associated data, then append the
    // caller's aad after a length prefix so header and caller-aad cannot be
    // confused with each other.
    let mut header = Vec::with_capacity(header_len(alg));
    header.extend_from_slice(&MAGIC);
    header.push(format.byte());
    header.push(alg.id());
    header.extend_from_slice(&nonce);
    header.extend_from_slice(&commit);

    let mut full_aad = header.clone();
    full_aad.extend_from_slice(&(aad.len() as u64).to_be_bytes());
    full_aad.extend_from_slice(aad);

    let ciphertext = match alg {
        AeadAlg::XChaCha20Poly1305 => {
            let cipher = XChaCha20Poly1305::new(key.as_bytes().into());
            let n = chacha20poly1305::XNonce::from_slice(&nonce);
            cipher
                .encrypt(
                    n,
                    chacha20poly1305::aead::Payload {
                        msg: plaintext,
                        aad: &full_aad,
                    },
                )
                .map_err(|_| CryptoError::Decryption)?
        }
        AeadAlg::Aes256Gcm => {
            let cipher = Aes256Gcm::new(key.as_bytes().into());
            let n = aes_gcm::Nonce::from_slice(&nonce);
            cipher
                .encrypt(
                    n,
                    aes_gcm::aead::Payload {
                        msg: plaintext,
                        aad: &full_aad,
                    },
                )
                .map_err(|_| CryptoError::Decryption)?
        }
    };

    let mut out = header;
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

/// Open a blob produced by [`seal`]. The algorithm and nonce are read from the
/// header; the commitment tag is recomputed from `key` and compared in constant
/// time *before* AEAD decryption. Any mismatch — wrong key, tampered header,
/// tampered ciphertext, or wrong `aad` — yields [`CryptoError::Decryption`].
pub fn open(key: &SymmetricKey, blob: &[u8], aad: &[u8]) -> Result<Vec<u8>> {
    open_as(WireFormat::Generic, key, blob, aad)
}

/// [`open`] for a blob of the `expected` wire format. Any other format is
/// refused before decryption. A [`WireFormat::Generic`] blob where a
/// [`WireFormat::ObjectBound`] one is expected fails as
/// [`CryptoError::Decryption`], like any other vault-object blob that does not
/// open: its `FORMAT` byte is unauthenticated until the blob opens, so it says
/// nothing about the object, and only [`crate::envelope::open_object`] reports
/// a format-1 object, once it has opened with the format-1 associated data. A
/// [`WireFormat::ObjectBound`] blob where a [`WireFormat::Generic`] one is
/// expected is not one the generic functions read
/// ([`CryptoError::MalformedInput`]).
pub(crate) fn open_as(
    expected: WireFormat,
    key: &SymmetricKey,
    blob: &[u8],
    aad: &[u8],
) -> Result<Vec<u8>> {
    // `wire_format` checks there is at least MAGIC+FORMAT+ALG to learn the
    // layout from.
    match (expected, wire_format(blob)?) {
        (expected, found) if expected == found => {}
        (WireFormat::ObjectBound, WireFormat::Generic) => return Err(CryptoError::Decryption),
        _ => return Err(CryptoError::MalformedInput("unsupported wire format")),
    }
    let alg = AeadAlg::from_id(blob[3])?;
    let nlen = alg.nonce_len();
    let hlen = header_len(alg);
    if blob.len() < hlen {
        return Err(CryptoError::MalformedInput(
            "blob too short for nonce+commit",
        ));
    }

    let nonce = &blob[4..4 + nlen];
    let stored_commit = &blob[4 + nlen..4 + nlen + COMMIT_LEN];
    let header = &blob[..hlen];
    let ciphertext = &blob[hlen..];

    // 1. Key-commitment check FIRST. This is the defence against
    //    invisible-salamander / key-substitution attacks: only the correct key
    //    reproduces the stored tag.
    let expected_commit = commitment_tag(key, nonce)?;
    if !ct_eq(&expected_commit, stored_commit) {
        return Err(CryptoError::Decryption);
    }

    // 2. AEAD decryption, with header (incl. commit tag) + caller aad authenticated.
    let mut full_aad = header.to_vec();
    full_aad.extend_from_slice(&(aad.len() as u64).to_be_bytes());
    full_aad.extend_from_slice(aad);

    let plaintext = match alg {
        AeadAlg::XChaCha20Poly1305 => {
            let cipher = XChaCha20Poly1305::new(key.as_bytes().into());
            let n = chacha20poly1305::XNonce::from_slice(nonce);
            cipher
                .decrypt(
                    n,
                    chacha20poly1305::aead::Payload {
                        msg: ciphertext,
                        aad: &full_aad,
                    },
                )
                .map_err(|_| CryptoError::Decryption)?
        }
        AeadAlg::Aes256Gcm => {
            let cipher = Aes256Gcm::new(key.as_bytes().into());
            let n = aes_gcm::Nonce::from_slice(nonce);
            cipher
                .decrypt(
                    n,
                    aes_gcm::aead::Payload {
                        msg: ciphertext,
                        aad: &full_aad,
                    },
                )
                .map_err(|_| CryptoError::Decryption)?
        }
    };

    Ok(plaintext)
}

/// The default AEAD backend for new ciphertexts.
pub const DEFAULT_ALG: AeadAlg = AeadAlg::XChaCha20Poly1305;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::key::KEY_LEN;

    /// Construct, for a *target* key the attacker does not control, a ciphertext
    /// that the attacker forged under their *own* key but with the target's
    /// commitment header swapped in — and prove that opening under either key is
    /// rejected, while opening under the genuine sealing key succeeds.
    ///
    /// This exercises the real invisible-salamander property: a non-committing
    /// AEAD would let a single ciphertext "belong" to two keys; the commitment
    /// tag must make any key other than the true sealing key fail *before* the
    /// AEAD tag is even checked.
    #[test]
    fn test_aead_commitment_rejects_key_substitution() {
        let key_a = SymmetricKey::from_bytes([0x11; KEY_LEN]);
        let key_b = SymmetricKey::from_bytes([0x22; KEY_LEN]);
        let msg = b"top-secret-DEK-material";

        // Genuine seal under key_a.
        let blob = seal(DEFAULT_ALG, &key_a, msg, b"ctx").unwrap();

        // The right key opens.
        assert_eq!(open(&key_a, &blob, b"ctx").unwrap(), msg);

        // A different key must NOT open, even though without a commitment tag an
        // attacker could in principle search for a colliding key. The commitment
        // tag is a function of the key, so key_b's tag differs.
        assert!(matches!(
            open(&key_b, &blob, b"ctx"),
            Err(CryptoError::Decryption)
        ));

        // Key-substitution attempt: take a blob legitimately sealed under key_b,
        // and overwrite its commitment tag region with key_a's commitment tag for
        // the same nonce (what an attacker forging a "dual-key" ciphertext would
        // try). Opening under key_a must fail the commitment check, and opening
        // under key_b must fail because the header (which the AEAD authenticates)
        // was altered.
        let blob_b = seal(DEFAULT_ALG, &key_b, msg, b"ctx").unwrap();
        let nlen = DEFAULT_ALG.nonce_len();
        let nonce_b = blob_b[4..4 + nlen].to_vec();
        let commit_a_for_nonce_b = commitment_tag(&key_a, &nonce_b).unwrap();
        let mut forged = blob_b.clone();
        forged[4 + nlen..4 + nlen + COMMIT_LEN].copy_from_slice(&commit_a_for_nonce_b);

        // key_a: commitment now matches, but AEAD authenticates the (mutated)
        // header as AAD, so the Poly1305 tag fails.
        assert!(matches!(
            open(&key_a, &forged, b"ctx"),
            Err(CryptoError::Decryption)
        ));
        // key_b: the commitment region no longer matches key_b's tag.
        assert!(matches!(
            open(&key_b, &forged, b"ctx"),
            Err(CryptoError::Decryption)
        ));
    }

    #[test]
    fn test_aes_gcm_backend_roundtrip_and_alg_in_header() {
        let key = SymmetricKey::generate();
        let blob = seal(AeadAlg::Aes256Gcm, &key, b"hello", b"aad").unwrap();
        assert_eq!(blob[3], 0x02, "alg id stored in header");
        assert_eq!(open(&key, &blob, b"aad").unwrap(), b"hello");
        // Wrong aad fails.
        assert!(open(&key, &blob, b"other").is_err());
    }

    #[test]
    fn test_wrong_aad_rejected() {
        let key = SymmetricKey::generate();
        let blob = seal(DEFAULT_ALG, &key, b"x", b"aad-1").unwrap();
        assert!(open(&key, &blob, b"aad-2").is_err());
        assert_eq!(open(&key, &blob, b"aad-1").unwrap(), b"x");
    }
}
