// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Ed25519 credential provenance signatures.
//!
//! AEAD provides confidentiality and integrity but **no sender authentication**
//! — any holder of the (symmetric) key could have produced a ciphertext. For
//! shared credentials the vault needs to prove *who* wrote a given version: the
//! authorized refresher signs each credential version with their Ed25519 key,
//! and every member verifies that signature before trusting a new version.
//!
//! The signed message is the canonical concatenation of the tuple
//! `(secret-id, version, ciphertext, timestamp)`, each field length-prefixed so
//! that no two distinct tuples can serialize to the same byte string
//! (canonicalization prevents signature-reuse / field-shifting attacks). A
//! domain-separation prefix is prepended so a provenance signature can never be
//! confused with a signature over some other vault structure.
//!
//! References:
//! - Ed25519: <https://www.rfc-editor.org/info/rfc8032>

use crate::error::{CryptoError, Result};
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use rand_core::OsRng;

/// Domain-separation prefix for provenance signatures.
const PROVENANCE_DOMAIN: &[u8] = b"AH/vault/provenance/v1";

/// An Ed25519 signing keypair. The signing key zeroizes on drop.
pub struct ProvenanceSigner {
    signing: SigningKey,
}

impl ProvenanceSigner {
    /// Generate a fresh Ed25519 signing keypair.
    pub fn generate() -> Self {
        Self {
            signing: SigningKey::generate(&mut OsRng),
        }
    }

    /// Reconstruct from raw 32-byte seed bytes.
    pub fn from_seed(seed: [u8; 32]) -> Self {
        Self {
            signing: SigningKey::from_bytes(&seed),
        }
    }

    /// Produce an independent copy of this signer (same Ed25519 seed). Lets a
    /// caller obtain an owned signer without holding a borrow of the structure
    /// the original lives in; both copies zeroize their seed on drop.
    pub fn clone_signer(&self) -> Self {
        Self {
            signing: self.signing.clone(),
        }
    }

    /// The public verifying key, safe to publish.
    pub fn verifying_key(&self) -> ProvenanceVerifier {
        ProvenanceVerifier {
            verifying: self.signing.verifying_key(),
        }
    }

    /// Sign the provenance tuple `(secret_id, version, ciphertext, timestamp)`.
    pub fn sign(
        &self,
        secret_id: &[u8],
        version: u64,
        ciphertext: &[u8],
        timestamp: i64,
    ) -> [u8; 64] {
        let msg = canonical_message(secret_id, version, ciphertext, timestamp);
        self.signing.sign(&msg).to_bytes()
    }
}

/// An Ed25519 public verifying key.
#[derive(Clone, Copy, Debug)]
pub struct ProvenanceVerifier {
    verifying: VerifyingKey,
}

impl ProvenanceVerifier {
    /// Construct from raw 32-byte public-key bytes.
    pub fn from_bytes(bytes: [u8; 32]) -> Result<Self> {
        let verifying = VerifyingKey::from_bytes(&bytes)
            .map_err(|_| CryptoError::InvalidParameter("invalid Ed25519 public key"))?;
        Ok(Self { verifying })
    }

    /// Raw 32-byte public-key encoding.
    pub fn to_bytes(self) -> [u8; 32] {
        self.verifying.to_bytes()
    }

    /// Verify a provenance signature over the tuple. Returns
    /// [`CryptoError::SignatureVerification`] on any mismatch or tamper.
    pub fn verify(
        &self,
        secret_id: &[u8],
        version: u64,
        ciphertext: &[u8],
        timestamp: i64,
        signature: &[u8; 64],
    ) -> Result<()> {
        let msg = canonical_message(secret_id, version, ciphertext, timestamp);
        let sig = Signature::from_bytes(signature);
        self.verifying
            .verify(&msg, &sig)
            .map_err(|_| CryptoError::SignatureVerification)
    }
}

/// Canonical, unambiguous serialization of the provenance tuple. Each
/// variable-length field is prefixed with its big-endian length so that field
/// boundaries cannot be shifted.
fn canonical_message(secret_id: &[u8], version: u64, ciphertext: &[u8], timestamp: i64) -> Vec<u8> {
    let mut m = Vec::with_capacity(
        PROVENANCE_DOMAIN.len() + 8 + secret_id.len() + 8 + 8 + ciphertext.len(),
    );
    m.extend_from_slice(PROVENANCE_DOMAIN);
    m.extend_from_slice(&(secret_id.len() as u64).to_be_bytes());
    m.extend_from_slice(secret_id);
    m.extend_from_slice(&version.to_be_bytes());
    m.extend_from_slice(&(ciphertext.len() as u64).to_be_bytes());
    m.extend_from_slice(ciphertext);
    m.extend_from_slice(&timestamp.to_be_bytes());
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A provenance signature verifies against the signer's public key and fails
    /// on any tampered field, a wrong key, or a tampered signature.
    #[test]
    fn test_ed25519_provenance_sign_verify() {
        let signer = ProvenanceSigner::generate();
        let verifier = signer.verifying_key();

        let secret_id = b"acct/openai/codex";
        let version = 7u64;
        let ciphertext = b"....opaque-sealed-bytes....";
        let timestamp = 1_750_000_000i64;

        let sig = signer.sign(secret_id, version, ciphertext, timestamp);

        // Valid tuple verifies.
        verifier.verify(secret_id, version, ciphertext, timestamp, &sig).unwrap();

        // Round-trip the public key through bytes.
        let v2 = ProvenanceVerifier::from_bytes(verifier.to_bytes()).unwrap();
        v2.verify(secret_id, version, ciphertext, timestamp, &sig).unwrap();

        // Each tampered field is rejected.
        assert!(
            verifier
                .verify(b"acct/openai/other", version, ciphertext, timestamp, &sig)
                .is_err()
        );
        assert!(verifier.verify(secret_id, version + 1, ciphertext, timestamp, &sig).is_err());
        assert!(verifier.verify(secret_id, version, b"tampered-ct", timestamp, &sig).is_err());
        assert!(verifier.verify(secret_id, version, ciphertext, timestamp + 1, &sig).is_err());

        // A forged signature from a different key is rejected.
        let attacker = ProvenanceSigner::generate();
        let forged = attacker.sign(secret_id, version, ciphertext, timestamp);
        assert!(verifier.verify(secret_id, version, ciphertext, timestamp, &forged).is_err());

        // A single tampered signature byte is rejected.
        let mut bad = sig;
        bad[0] ^= 0x01;
        assert!(verifier.verify(secret_id, version, ciphertext, timestamp, &bad).is_err());
    }
}
