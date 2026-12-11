// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Format-2 **object binding**: the associated data that ties a sealed vault
//! object to the vault, the object id, the version and the tombstone flag it
//! was written with.
//!
//! ## Why
//!
//! The relay that stores a vault's objects holds every ciphertext the vault
//! ever pushed and labels each object it serves with an id and a version. A
//! format-1 object binds only constant tags (`AH/vault/secret/v1`,
//! `AH/vault/dek-wrap/v1`), so the relay could serve an old ciphertext under a
//! newer version (bringing a deleted secret back above the version floor),
//! replay a tombstone over an object created again after it, or move a
//! ciphertext to another object id or vault. Under format 2 the reader opens an
//! object under the labels it was served with, and any relabelling fails as an
//! ordinary decryption failure.
//!
//! ## Encoding
//!
//! An object is two AEAD blobs, the DEK wrapped under the KEK (UMK or Team Key)
//! and the payload sealed under the DEK. Their associated data are, with `‖`
//! for concatenation and `u64be` a big-endian unsigned 64-bit integer:
//!
//! ```text
//! dek_wrap_ad = "AH/vault/dek-wrap/v2" ‖ u64be(len(vault_id)) ‖ vault_id
//!               ‖ u64be(len(object_id)) ‖ object_id ‖ u64be(version) ‖ tombstone
//!               ‖ SHA-256(payload)
//! payload_ad  = "AH/vault/secret/v2"   ‖ u64be(len(vault_id)) ‖ vault_id
//!               ‖ u64be(len(object_id)) ‖ object_id ‖ tombstone
//! ```
//!
//! `tombstone` is one byte, `0x01` or `0x00`, and `SHA-256(payload)` is the
//! 32-byte digest of the whole payload blob, header included
//! ([`payload_digest`]). Each variable field is length-prefixed and each other
//! field has a fixed width, so the encoding is injective, and the distinct
//! prefixes keep a DEK wrap from opening as a payload. The AEAD layer
//! authenticates the encoding after the blob header, whose `FORMAT` byte is
//! `0x02` ([`crate::aead::WireFormat::ObjectBound`]).
//!
//! ## Why the version and the digest are bound by the DEK wrap only
//!
//! An object's version advances without its content changing: a Team Key
//! rewrap leaves the payload byte-for-byte unchanged, and a write refused with
//! `409` is written again at the stored version + 1. Each needs the KEK but not
//! the plaintext and rewrites only the DEK wrap
//! ([`crate::envelope::rebind_object_dek`]), so the DEK wrap carries the
//! version and the payload carries the three values that never change for one
//! payload. The DEK wrap also carries the digest of the payload blob, so it
//! opens next to that one payload only, and a rewrite keeps the digest. Every
//! content write uses a fresh DEK, and key commitment ([`crate::aead`]) keeps a
//! payload sealed under another DEK from opening under it. A party that knows
//! a DEK but not the KEK (a member removed from a team, whose DEKs a Team Key
//! rewrap keeps) can seal another payload under that DEK, but that payload has
//! another digest, so no DEK wrap of the object opens next to it.
//!
//! Spec: `specs/Platform-Login-and-Credential-Sync.md` § "Object binding",
//! which also defines the vault id (`personal:` followed by the vault
//! fingerprint in hex, or `team:` followed by the team id) and the version 0 of
//! objects that are never synced.

use crate::error::{CryptoError, Result};
use sha2::{Digest, Sha256};

/// Length of [`payload_digest`]: a SHA-256 digest.
pub const PAYLOAD_DIGEST_LEN: usize = 32;

/// The digest a format-2 DEK wrap binds: SHA-256 of the whole payload blob
/// (`sealed_secret`), header included. Sealing computes it over the payload it
/// just sealed; opening and re-binding compute it over the payload they are
/// given, so a DEK wrap opens only next to the payload it was written with.
pub fn payload_digest(sealed_secret: &[u8]) -> [u8; PAYLOAD_DIGEST_LEN] {
    Sha256::digest(sealed_secret).into()
}

/// Prefix of the associated data of a format-2 object's DEK wrap.
pub const DEK_WRAP_AD_PREFIX: &[u8] = b"AH/vault/dek-wrap/v2";

/// Prefix of the associated data of a format-2 object's payload.
pub const PAYLOAD_AD_PREFIX: &[u8] = b"AH/vault/secret/v2";

/// The four values a format-2 vault object is bound to.
///
/// The byte strings are borrowed: an object binding is built from labels the
/// caller already holds (its vault id, the id and version the relay served),
/// for one seal or open. None of the values is secret.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct ObjectBinding<'a> {
    /// The vault the object belongs to: `personal:` followed by the vault
    /// fingerprint in hex, or `team:` followed by the team id. Non-empty.
    pub vault_id: &'a [u8],
    /// The id the relay stores the object under. Non-empty.
    pub object_id: &'a [u8],
    /// The relay version the object is written at (from 1), or 0 for an object
    /// that is never synced.
    pub version: u64,
    /// Whether the payload is a deletion or holder tombstone.
    pub tombstone: bool,
}

impl<'a> ObjectBinding<'a> {
    /// The binding of a live (non-tombstone) object.
    pub const fn live(vault_id: &'a [u8], object_id: &'a [u8], version: u64) -> Self {
        Self {
            vault_id,
            object_id,
            version,
            tombstone: false,
        }
    }

    /// The binding of a deletion or holder tombstone.
    pub const fn tombstone(vault_id: &'a [u8], object_id: &'a [u8], version: u64) -> Self {
        Self {
            vault_id,
            object_id,
            version,
            tombstone: true,
        }
    }

    /// The same binding at another version.
    pub const fn at_version(self, version: u64) -> Self {
        Self { version, ..self }
    }

    /// The same binding with another tombstone flag.
    pub const fn with_tombstone(self, tombstone: bool) -> Self {
        Self { tombstone, ..self }
    }

    /// Whether `other` binds the same payload: the same vault id, object id and
    /// tombstone flag, at any version. A DEK can be re-wrapped from one binding
    /// to another only when this holds, because the payload stays as it is.
    pub fn binds_same_payload(&self, other: &ObjectBinding<'_>) -> bool {
        self.vault_id == other.vault_id
            && self.object_id == other.object_id
            && self.tombstone == other.tombstone
    }

    /// The canonical associated data of the object's DEK wrap (`dek_wrap_ad`),
    /// next to the payload whose [`payload_digest`] is `payload_digest`.
    ///
    /// Fails with [`CryptoError::InvalidParameter`] when the vault id or the
    /// object id is empty.
    pub fn dek_wrap_ad(&self, payload_digest: &[u8; PAYLOAD_DIGEST_LEN]) -> Result<Vec<u8>> {
        let mut ad = self.encode_ids(DEK_WRAP_AD_PREFIX, 8 + 1 + PAYLOAD_DIGEST_LEN)?;
        ad.extend_from_slice(&self.version.to_be_bytes());
        ad.push(u8::from(self.tombstone));
        ad.extend_from_slice(payload_digest);
        Ok(ad)
    }

    /// The canonical associated data of the object's payload (`payload_ad`).
    ///
    /// Fails with [`CryptoError::InvalidParameter`] when the vault id or the
    /// object id is empty.
    pub fn payload_ad(&self) -> Result<Vec<u8>> {
        let mut ad = self.encode_ids(PAYLOAD_AD_PREFIX, 1)?;
        ad.push(u8::from(self.tombstone));
        Ok(ad)
    }

    /// The start both associated data share: the prefix and the
    /// length-prefixed vault id and object id, with room for `tail` more bytes.
    fn encode_ids(&self, prefix: &[u8], tail: usize) -> Result<Vec<u8>> {
        if self.vault_id.is_empty() {
            return Err(CryptoError::InvalidParameter(
                "object binding: the vault id must not be empty",
            ));
        }
        if self.object_id.is_empty() {
            return Err(CryptoError::InvalidParameter(
                "object binding: the object id must not be empty",
            ));
        }
        let mut ad = Vec::with_capacity(
            prefix.len() + 8 + self.vault_id.len() + 8 + self.object_id.len() + tail,
        );
        ad.extend_from_slice(prefix);
        push_length_prefixed(&mut ad, self.vault_id);
        push_length_prefixed(&mut ad, self.object_id);
        Ok(ad)
    }
}

impl core::fmt::Debug for ObjectBinding<'_> {
    /// The ids are printed as escaped ASCII, so a log shows `personal:…` and
    /// `acct_…` rather than byte arrays. None of the values is secret.
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("ObjectBinding")
            .field(
                "vault_id",
                &format_args!("\"{}\"", self.vault_id.escape_ascii()),
            )
            .field(
                "object_id",
                &format_args!("\"{}\"", self.object_id.escape_ascii()),
            )
            .field("version", &self.version)
            .field("tombstone", &self.tombstone)
            .finish()
    }
}

/// Append `u64be(len(field)) ‖ field`.
pub(crate) fn push_length_prefixed(out: &mut Vec<u8>, field: &[u8]) {
    out.extend_from_slice(&(field.len() as u64).to_be_bytes());
    out.extend_from_slice(field);
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIGEST: [u8; PAYLOAD_DIGEST_LEN] = [0x5a; PAYLOAD_DIGEST_LEN];

    /// Shifting bytes between the vault id and the object id changes the
    /// encoding: the length prefixes keep the field boundaries.
    #[test]
    fn test_object_binding_length_prefixes_keep_field_boundaries() {
        let a = ObjectBinding::live(b"team:ops", b"acct_x", 1);
        let b = ObjectBinding::live(b"team:op", b"sacct_x", 1);
        assert_ne!(
            a.dek_wrap_ad(&DIGEST).unwrap(),
            b.dek_wrap_ad(&DIGEST).unwrap()
        );
        assert_ne!(a.payload_ad().unwrap(), b.payload_ad().unwrap());
    }

    /// The payload encoding carries no version, the DEK-wrap encoding does,
    /// and the two never coincide.
    #[test]
    fn test_object_binding_version_is_in_the_dek_wrap_only() {
        let v1 = ObjectBinding::live(b"team:ops", b"acct_x", 1);
        let v2 = v1.at_version(2);
        assert_eq!(v1.payload_ad().unwrap(), v2.payload_ad().unwrap());
        assert_ne!(
            v1.dek_wrap_ad(&DIGEST).unwrap(),
            v2.dek_wrap_ad(&DIGEST).unwrap()
        );
        assert_ne!(v1.payload_ad().unwrap(), v1.dek_wrap_ad(&DIGEST).unwrap());
        assert!(v1.binds_same_payload(&v2));
        assert!(!v1.binds_same_payload(&v2.with_tombstone(true)));
    }

    /// The DEK-wrap encoding ends with the payload digest, so two payloads
    /// never share a DEK-wrap encoding.
    #[test]
    fn test_object_binding_dek_wrap_ends_with_the_payload_digest() {
        let binding = ObjectBinding::live(b"team:ops", b"acct_x", 1);
        let other = payload_digest(b"another payload blob");
        let ad = binding.dek_wrap_ad(&DIGEST).unwrap();
        assert!(ad.ends_with(&DIGEST));
        assert_ne!(ad, binding.dek_wrap_ad(&other).unwrap());
    }

    #[test]
    fn test_object_binding_debug_prints_ids_as_text() {
        let binding = ObjectBinding::tombstone(b"team:ops", b"acct_\x01", 7);
        assert_eq!(
            format!("{binding:?}"),
            "ObjectBinding { vault_id: \"team:ops\", object_id: \"acct_\\x01\", version: 7, tombstone: true }"
        );
    }
}
