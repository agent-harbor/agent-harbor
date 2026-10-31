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

/// Domain-separation prefix for **Extra publish** signatures. Distinct from
/// [`PROVENANCE_DOMAIN`] so an Extra-version signature can never be confused
/// with a vault credential-provenance signature (or vice versa), even though
/// both reuse the same Ed25519 keypair primitive.
const EXTRA_PUBLISH_DOMAIN: &[u8] = b"AH/extra/publish/v1";

/// Account-authenticated Extra signatures must never verify as legacy tuples.
const EXTRA_ACCOUNT_PUBLISH_DOMAIN: &[u8] = b"AH/extra/publish/v2";

/// Domain-separation prefix for **chat history bundle** signatures (the `AHH1`
/// file of `ah chat-history export`, `specs/Encrypted-Chat-History-Database.md`
/// § "Moving history between devices"). The signed message is this prefix
/// followed by the SHA-256 digest of every bundle byte before the signature.
const CHAT_HISTORY_BUNDLE_DOMAIN: &[u8] = b"AH/chat-history/bundle/v1";

/// Domain-separation prefix for opaque, caller-canonicalized **context**
/// signatures. Unlike the tuple domains above, the caller supplies an
/// already-unambiguous `context` byte string together with a short `label`
/// naming the sub-use, and both are length-prefixed into the signed message.
///
/// This is the primitive the Remote Key Holders milestone (SDS20,
/// `specs/Sensitive-Data-Sources.md` § "Remote key holders") builds its
/// device-bound request signatures and its confidential-VM attestation
/// signatures on, so neither of those re-implements Ed25519 or the
/// domain-separation framing. Because the prefix differs from every tuple
/// domain above, such a signature can never be confused with a vault
/// provenance, Extra or chat-history signature, and the per-call `label`
/// separates one context use from another under the same device key.
const CONTEXT_DOMAIN: &[u8] = b"AH/context/v1";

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

    /// The raw 32-byte Ed25519 seed, so a caller can persist a generated keypair
    /// and reconstruct it later via [`ProvenanceSigner::from_seed`]. Handle as
    /// secret material (it zeroizes on drop only inside this type).
    pub fn to_seed(&self) -> [u8; 32] {
        self.signing.to_bytes()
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

    /// Sign an **Extra publish** version identity `(name, version, content_hash)`
    /// under the legacy [`EXTRA_PUBLISH_DOMAIN`] domain. It authenticates the
    /// key and version tuple, NOT an account label that may share that key.
    /// New publications use [`Self::sign_extra_for_account`].
    pub fn sign_extra(&self, name: &str, version: &str, content_hash: &str) -> [u8; 64] {
        let msg = canonical_extra_message(name, version, content_hash);
        self.signing.sign(&msg).to_bytes()
    }

    /// Sign `(publisher_account, name, version, content_hash)` in the distinct
    /// v2 Extra domain. Fields are UTF-8 bytes prefixed by their u64 BE lengths.
    /// The account is authenticated even when several accounts share one key.
    pub fn sign_extra_for_account(
        &self,
        publisher_account: &str,
        name: &str,
        version: &str,
        content_hash: &str,
    ) -> [u8; 64] {
        let msg = canonical_extra_account_message(publisher_account, name, version, content_hash);
        self.signing.sign(&msg).to_bytes()
    }

    /// Sign the SHA-256 `digest` of a chat history bundle (every byte before
    /// its signature) under the dedicated bundle domain, so the signature can
    /// never be confused with a provenance or Extra signature.
    pub fn sign_chat_history_bundle(&self, digest: &[u8; 32]) -> [u8; 64] {
        self.signing.sign(&chat_history_bundle_message(digest)).to_bytes()
    }

    /// Sign an opaque, caller-canonicalized `context` under `label` in the
    /// dedicated [`CONTEXT_DOMAIN`]. The caller must make `context`
    /// unambiguous (length-prefix its own fields); `label` and `context` are
    /// each length-prefixed into the signed message so no two distinct
    /// `(label, context)` pairs collide. Used by SDS20 for device-bound
    /// holder-request signatures and confidential-VM attestation signatures.
    pub fn sign_context(&self, label: &[u8], context: &[u8]) -> [u8; 64] {
        self.signing.sign(&context_message(label, context)).to_bytes()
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

    /// Verify an **Extra publish** signature over `(name, version, content_hash)`.
    /// Returns [`CryptoError::SignatureVerification`] on any mismatch or tamper
    /// (a changed field, a wrong key, or a tampered signature).
    /// Valid legacy wire bytes remain compatible, but weak-key and malleable
    /// forgeries are deliberately rejected. See
    /// <https://docs.rs/ed25519-dalek/2.2.0/ed25519_dalek/struct.VerifyingKey.html#method.verify_strict>.
    pub fn verify_extra(
        &self,
        name: &str,
        version: &str,
        content_hash: &str,
        signature: &[u8; 64],
    ) -> Result<()> {
        let msg = canonical_extra_message(name, version, content_hash);
        let sig = Signature::from_bytes(signature);
        self.verifying
            .verify_strict(&msg, &sig)
            .map_err(|_| CryptoError::SignatureVerification)
    }

    /// Strictly verify an account-authenticated v2 Extra signature. This does
    /// not accept v1 signatures and never falls back to a different domain.
    pub fn verify_extra_for_account(
        &self,
        publisher_account: &str,
        name: &str,
        version: &str,
        content_hash: &str,
        signature: &[u8; 64],
    ) -> Result<()> {
        let msg = canonical_extra_account_message(publisher_account, name, version, content_hash);
        self.verifying
            .verify_strict(&msg, &Signature::from_bytes(signature))
            .map_err(|_| CryptoError::SignatureVerification)
    }

    /// Strictly verify a chat history bundle signature over `digest` (see
    /// [`ProvenanceSigner::sign_chat_history_bundle`]). Returns
    /// [`CryptoError::SignatureVerification`] for a wrong key, a changed
    /// digest or a tampered signature; weak-key and malleable forgeries are
    /// rejected (`verify_strict`).
    pub fn verify_chat_history_bundle(
        &self,
        digest: &[u8; 32],
        signature: &[u8; 64],
    ) -> Result<()> {
        self.verifying
            .verify_strict(
                &chat_history_bundle_message(digest),
                &Signature::from_bytes(signature),
            )
            .map_err(|_| CryptoError::SignatureVerification)
    }

    /// Strictly verify a context signature over `(label, context)` (see
    /// [`ProvenanceSigner::sign_context`]). Returns
    /// [`CryptoError::SignatureVerification`] for a wrong key, a changed
    /// label or context, or a tampered signature; weak-key and malleable
    /// forgeries are rejected (`verify_strict`).
    pub fn verify_context(&self, label: &[u8], context: &[u8], signature: &[u8; 64]) -> Result<()> {
        self.verifying
            .verify_strict(
                &context_message(label, context),
                &Signature::from_bytes(signature),
            )
            .map_err(|_| CryptoError::SignatureVerification)
    }
}

/// The signed message of a chat history bundle: the domain, then the
/// fixed-length digest (a fixed-size field needs no length prefix).
fn chat_history_bundle_message(digest: &[u8; 32]) -> Vec<u8> {
    let mut m = Vec::with_capacity(CHAT_HISTORY_BUNDLE_DOMAIN.len() + digest.len());
    m.extend_from_slice(CHAT_HISTORY_BUNDLE_DOMAIN);
    m.extend_from_slice(digest);
    m
}

/// The signed message of a context signature: the domain, then the
/// length-prefixed `label`, then the length-prefixed `context`.
fn context_message(label: &[u8], context: &[u8]) -> Vec<u8> {
    let mut m = Vec::with_capacity(CONTEXT_DOMAIN.len() + 8 + label.len() + 8 + context.len());
    m.extend_from_slice(CONTEXT_DOMAIN);
    m.extend_from_slice(&(label.len() as u64).to_be_bytes());
    m.extend_from_slice(label);
    m.extend_from_slice(&(context.len() as u64).to_be_bytes());
    m.extend_from_slice(context);
    m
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

/// Canonical, unambiguous serialization of an Extra publish tuple
/// `(name, version, content_hash)`. Each field is length-prefixed so field
/// boundaries cannot be shifted, and the [`EXTRA_PUBLISH_DOMAIN`] prefix keeps
/// the signature distinct from every other AH signature domain.
fn canonical_extra_message(name: &str, version: &str, content_hash: &str) -> Vec<u8> {
    canonical_extra_fields(EXTRA_PUBLISH_DOMAIN, &[name, version, content_hash])
}

fn canonical_extra_account_message(
    publisher_account: &str,
    name: &str,
    version: &str,
    content_hash: &str,
) -> Vec<u8> {
    canonical_extra_fields(
        EXTRA_ACCOUNT_PUBLISH_DOMAIN,
        &[publisher_account, name, version, content_hash],
    )
}

/// Both Extra schemes share only the framing primitive, never their domains.
fn canonical_extra_fields(domain: &[u8], fields: &[&str]) -> Vec<u8> {
    let mut m = Vec::with_capacity(
        domain.len() + fields.iter().map(|field| 8 + field.len()).sum::<usize>(),
    );
    m.extend_from_slice(domain);
    for field in fields {
        m.extend_from_slice(&(field.len() as u64).to_be_bytes());
        m.extend_from_slice(field.as_bytes());
    }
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

    /// An Extra publish signature verifies against the publisher's public key and
    /// fails on any tampered field, a wrong key, or a tampered signature. The
    /// Extra domain is separated from the vault-provenance domain: a signature
    /// produced by [`ProvenanceSigner::sign`] never verifies as an Extra
    /// signature over the "same-looking" fields.
    #[test]
    fn test_extra_publish_sign_verify() {
        let publisher = ProvenanceSigner::generate();
        let verifier = publisher.verifying_key();

        let (name, version, hash) = ("figma-wireframing", "1.0.0", "0123abcd");
        let sig = publisher.sign_extra(name, version, hash);

        // Valid tuple verifies, including after a public-key byte round-trip.
        verifier.verify_extra(name, version, hash, &sig).unwrap();
        let v2 = ProvenanceVerifier::from_bytes(verifier.to_bytes()).unwrap();
        v2.verify_extra(name, version, hash, &sig).unwrap();

        // Each tampered field is rejected.
        assert!(verifier.verify_extra("other-extra", version, hash, &sig).is_err());
        assert!(verifier.verify_extra(name, "2.0.0", hash, &sig).is_err());
        assert!(verifier.verify_extra(name, version, "deadbeef", &sig).is_err());

        // A signature from a different key is rejected.
        let attacker = ProvenanceSigner::generate();
        let forged = attacker.sign_extra(name, version, hash);
        assert!(verifier.verify_extra(name, version, hash, &forged).is_err());

        // A single tampered signature byte is rejected.
        let mut bad = sig;
        bad[0] ^= 0x01;
        assert!(verifier.verify_extra(name, version, hash, &bad).is_err());

        // Domain separation: a vault-provenance signature over the same bytes is
        // NOT a valid Extra signature (and vice versa).
        let cross = publisher.sign(name.as_bytes(), 0, version.as_bytes(), 0);
        assert!(verifier.verify_extra(name, version, hash, &cross).is_err());
    }

    /// A chat history bundle signature verifies only for its own key and
    /// digest, every flipped signature byte fails, and signatures of the other
    /// domains never verify as bundle signatures.
    #[test]
    fn test_chat_history_bundle_sign_verify() {
        let signer = ProvenanceSigner::generate();
        let verifier = signer.verifying_key();
        let digest = [0x5au8; 32];

        let sig = signer.sign_chat_history_bundle(&digest);
        verifier.verify_chat_history_bundle(&digest, &sig).unwrap();

        let mut other_digest = digest;
        other_digest[31] ^= 0x01;
        assert!(verifier.verify_chat_history_bundle(&other_digest, &sig).is_err());

        let attacker = ProvenanceSigner::generate();
        let forged = attacker.sign_chat_history_bundle(&digest);
        assert!(verifier.verify_chat_history_bundle(&digest, &forged).is_err());

        for i in 0..sig.len() {
            let mut bad = sig;
            bad[i] ^= 0x01;
            assert!(
                verifier.verify_chat_history_bundle(&digest, &bad).is_err(),
                "flipped signature byte {i} must fail"
            );
        }

        // Domain separation from the provenance and Extra domains.
        let provenance = signer.sign(&digest, 0, &digest, 0);
        assert!(verifier.verify_chat_history_bundle(&digest, &provenance).is_err());
        let extra = signer.sign_extra("a", "b", "c");
        assert!(verifier.verify_chat_history_bundle(&digest, &extra).is_err());
    }

    /// A context signature verifies only for its own key, label and context;
    /// a changed label, a changed context, a wrong key, every flipped
    /// signature byte, and signatures from the other domains all fail.
    #[test]
    fn test_context_sign_verify() {
        let signer = ProvenanceSigner::generate();
        let verifier = signer.verifying_key();
        let label = b"holder-request";
        let context = b"\x00\x00\x00\x04abcd-canonical-request-bytes";

        let sig = signer.sign_context(label, context);
        verifier.verify_context(label, context, &sig).unwrap();

        // Round-trip the public key through bytes.
        let v2 = ProvenanceVerifier::from_bytes(verifier.to_bytes()).unwrap();
        v2.verify_context(label, context, &sig).unwrap();

        // A changed label or context is rejected.
        assert!(verifier.verify_context(b"attestation", context, &sig).is_err());
        assert!(verifier.verify_context(label, b"other-context", &sig).is_err());

        // A signature from a different key is rejected.
        let attacker = ProvenanceSigner::generate();
        let forged = attacker.sign_context(label, context);
        assert!(verifier.verify_context(label, context, &forged).is_err());

        // Every flipped signature byte is rejected.
        for i in 0..sig.len() {
            let mut bad = sig;
            bad[i] ^= 0x01;
            assert!(
                verifier.verify_context(label, context, &bad).is_err(),
                "flipped signature byte {i} must fail"
            );
        }

        // Length-prefix framing: moving a byte from the end of the label to
        // the start of the context is a different message, so the signature
        // over (label, context) does not verify over (label', context').
        let sig_split = signer.sign_context(b"holder", b"-requestX");
        assert!(verifier.verify_context(b"holder-", b"requestX", &sig_split).is_err());

        // Domain separation: a chat-history signature over the same-looking
        // bytes is not a valid context signature.
        let digest = [0x11u8; 32];
        let cross = signer.sign_chat_history_bundle(&digest);
        assert!(verifier.verify_context(label, &digest, &cross).is_err());
    }
}
