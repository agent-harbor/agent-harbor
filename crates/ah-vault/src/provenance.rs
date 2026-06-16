// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Authorized-refresher provenance for team-shared credentials (milestone M7).
//!
//! ## Model (design §"Authorized refresher, shared use")
//!
//! A team-shared secret has the "one authorized refresher writes, all members
//! read" property. Confidentiality + integrity come from the AEAD seal under the
//! Team-Key-wrapped DEK ([`crate::team::SharedObject`]), but AEAD provides **no
//! sender authentication** — every member holds the Team Key, so any of them
//! could fabricate a ciphertext. M7 adds the missing *who-wrote-this* proof.
//!
//! - The team **designates an authorized refresher** ([`RefresherDesignation`]):
//!   a member id bound to that member's **published Ed25519 public key**. A team
//!   default applies to every shared secret, with an optional **per-secret
//!   override**. The designation is stored in the team state
//!   ([`crate::team::TeamState`]), so it is server-readable metadata, never a
//!   secret.
//! - On every write/refresh of a shared secret, the refresher **signs the tuple
//!   `(secret-id, version, ciphertext, timestamp)`** with their Ed25519 identity
//!   key (reusing the M0 [`ah_vault_crypto::sign`] primitive). The signature +
//!   the signer id + the version + the timestamp are attached to the
//!   [`crate::team::SharedObject`] as a [`SharedProvenance`] record. `ciphertext`
//!   is the object's opaque `sealed_secret` AEAD blob, so the signature is bound
//!   to the exact encrypted payload the members will open.
//! - **Member clients verify** the signature against the *authorized refresher's*
//!   published Ed25519 key **before trusting/using a new version**
//!   ([`SharedProvenance::verify`]). A missing, tampered, or non-authorized-signer
//!   signature is rejected ([`crate::error::VaultError::MissingProvenance`] /
//!   [`crate::error::VaultError::ProvenanceVerification`]).
//!
//! The server-side advisory write-rejection (Pass A) is defense-in-depth + audit;
//! the **authoritative** guarantee is this client-verified signature. Even if a
//! malicious server relays a version signed by a non-authorized member, members
//! verify against the *authorized refresher's* key and the relayed forgery fails.

use crate::error::{Result, VaultError};
use ah_vault_crypto::sign::{ProvenanceSigner, ProvenanceVerifier};
use serde::{Deserialize, Serialize};

/// An **authorized-refresher designation**: the member id permitted to write a
/// shared secret, bound to that member's published Ed25519 public key. Stored in
/// the team state as server-readable metadata (no secret material).
///
/// Binding the id to a concrete public key is what makes the guarantee
/// *cryptographic* rather than a bare ACL: members verify a refresh against this
/// exact key, so a different member signing under their own key — even relayed by
/// the server claiming the right id — fails verification.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefresherDesignation {
    /// The authorized refresher's stable member id.
    pub member_id: String,
    /// The authorized refresher's published Ed25519 public key. Members verify
    /// every shared-secret version against this key.
    #[serde(with = "crate::hex::array32")]
    pub ed25519_public: [u8; 32],
}

impl RefresherDesignation {
    /// Construct a designation from a member id + their Ed25519 public key.
    pub fn new(member_id: impl Into<String>, ed25519_public: [u8; 32]) -> Self {
        Self {
            member_id: member_id.into(),
            ed25519_public,
        }
    }

    /// The [`ProvenanceVerifier`] for this designation's public key, used by
    /// members to verify a shared-secret version.
    pub fn verifier(&self) -> Result<ProvenanceVerifier> {
        Ok(ProvenanceVerifier::from_bytes(self.ed25519_public)?)
    }
}

/// The provenance record attached to a [`crate::team::SharedObject`]: who signed
/// this version, at what version + timestamp, and the Ed25519 signature over the
/// `(secret-id, version, ciphertext, timestamp)` tuple.
///
/// This is non-secret metadata: it travels with the (opaque) shared object
/// through the blind-relay sync so every member can verify it locally.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharedProvenance {
    /// The member id that produced this signature (claimed signer). Verification
    /// does **not** trust this field for the key — it verifies against the team's
    /// *authorized* designation. The field is retained for audit/display and so a
    /// mismatch with the authorized id can be surfaced.
    pub signer_id: String,
    /// The credential version this signature commits to (matches the object's
    /// sync-state version / the value signed).
    pub version: u64,
    /// The Unix-seconds timestamp this signature commits to.
    pub timestamp: i64,
    /// The Ed25519 signature (64 bytes) over the canonical
    /// `(secret-id, version, ciphertext, timestamp)` tuple.
    #[serde(with = "crate::hex::vec")]
    pub signature: Vec<u8>,
}

impl SharedProvenance {
    /// Produce a provenance record: the refresher signs the tuple
    /// `(secret_id, version, ciphertext, timestamp)` with their Ed25519 key.
    ///
    /// `ciphertext` must be the object's opaque `sealed_secret` AEAD blob, so the
    /// signature binds to the exact encrypted payload.
    pub fn sign(
        signer_id: impl Into<String>,
        signer: &ProvenanceSigner,
        secret_id: &str,
        version: u64,
        ciphertext: &[u8],
        timestamp: i64,
    ) -> Self {
        let signature = signer.sign(secret_id.as_bytes(), version, ciphertext, timestamp).to_vec();
        Self {
            signer_id: signer_id.into(),
            version,
            timestamp,
            signature,
        }
    }

    /// The signature as a fixed 64-byte array, or a [`VaultError::Malformed`] if
    /// the stored blob is the wrong length.
    fn signature_bytes(&self) -> Result<[u8; 64]> {
        self.signature
            .as_slice()
            .try_into()
            .map_err(|_| VaultError::Malformed("provenance signature has wrong length"))
    }

    /// **Member-side verification** of a shared-secret version against the team's
    /// *authorized refresher* designation. Returns
    /// [`VaultError::ProvenanceVerification`] on any failure: a tampered tuple, a
    /// tampered signature, a signature from a key other than the authorized
    /// refresher's, or a wrong length.
    ///
    /// `secret_id`, `version`, `ciphertext`, and `timestamp` must be taken from
    /// the object being verified (the version + timestamp are read from `self`,
    /// the secret id + ciphertext from the [`crate::team::SharedObject`]), so the
    /// member checks the signature over exactly the bytes it is about to trust.
    pub fn verify(
        &self,
        secret_id: &str,
        ciphertext: &[u8],
        authorized: &RefresherDesignation,
    ) -> Result<()> {
        let sig = self.signature_bytes()?;
        let verifier = authorized.verifier()?;
        verifier
            .verify(
                secret_id.as_bytes(),
                self.version,
                ciphertext,
                self.timestamp,
                &sig,
            )
            .map_err(|_| VaultError::ProvenanceVerification(secret_id.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A provenance record round-trips: the authorized refresher signs and a
    /// member verifies against the published designation; a non-authorized
    /// signer's signature is rejected even though it is itself valid Ed25519.
    #[test]
    fn provenance_sign_then_member_verifies() {
        let refresher = ProvenanceSigner::generate();
        let designation = RefresherDesignation::new("alice", refresher.verifying_key().to_bytes());

        let secret_id = "acct/work/codex";
        let ciphertext = b"....opaque-sealed-bytes....";
        let prov =
            SharedProvenance::sign("alice", &refresher, secret_id, 3, ciphertext, 1_750_000_000);

        // The member verifies against the authorized refresher's published key.
        prov.verify(secret_id, ciphertext, &designation)
            .expect("authorized signature verifies");

        // A DIFFERENT (non-authorized) member's signature does not verify against
        // the authorized designation, even though it is a structurally valid sig.
        let other = ProvenanceSigner::generate();
        let forged =
            SharedProvenance::sign("mallory", &other, secret_id, 3, ciphertext, 1_750_000_000);
        assert!(matches!(
            forged.verify(secret_id, ciphertext, &designation),
            Err(VaultError::ProvenanceVerification(_))
        ));

        // Tampering with the committed ciphertext, version, or timestamp fails.
        assert!(prov.verify(secret_id, b"tampered", &designation).is_err());
        let mut wrong_version = prov.clone();
        wrong_version.version += 1;
        assert!(wrong_version.verify(secret_id, ciphertext, &designation).is_err());
        let mut wrong_ts = prov.clone();
        wrong_ts.timestamp += 1;
        assert!(wrong_ts.verify(secret_id, ciphertext, &designation).is_err());

        // A single flipped signature byte is rejected.
        let mut bad = prov.clone();
        bad.signature[0] ^= 0x01;
        assert!(bad.verify(secret_id, ciphertext, &designation).is_err());

        // A wrong-length signature is a Malformed error (not a panic).
        let mut short = prov.clone();
        short.signature.truncate(10);
        assert!(matches!(
            short.verify(secret_id, ciphertext, &designation),
            Err(VaultError::Malformed(_))
        ));
    }
}
