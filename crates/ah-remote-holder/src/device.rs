// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The client's device-bound key material.
//!
//! A client that pairs with a remote holder owns two keys that never leave the
//! device:
//!
//! * a **device-bound signing key** (Ed25519, from [`ah_vault_crypto::sign`]),
//!   used to sign every request to the holder so the holder can bind a request
//!   to the paired device, and
//! * a **recipient key** (X25519, from [`ah_vault_crypto::wrap`]), the address
//!   the holder seals its share to, so the served share is readable only on
//!   this device.
//!
//! On a real device both are bound to the platform secure element (Keychain /
//! TPM / DPAPI); that per-OS binding is outstanding (see the crate docs). Here
//! the keys are ordinary in-memory keys so the protocol and its refusals can be
//! exercised with invented fixtures.

use ah_vault_crypto::sign::{ProvenanceSigner, ProvenanceVerifier};
use ah_vault_crypto::wrap::{RecipientKeypair, RecipientPublicKey};

/// A client's device-bound key pair set: an Ed25519 signing key and an X25519
/// recipient key.
pub struct DeviceKey {
    signer: ProvenanceSigner,
    recipient: RecipientKeypair,
}

impl DeviceKey {
    /// Generate a fresh device key (both sub-keys random).
    pub fn generate() -> Self {
        Self {
            signer: ProvenanceSigner::generate(),
            recipient: RecipientKeypair::generate(),
        }
    }

    /// The device-bound signing public key, as 32 raw bytes. This is the
    /// identity the holder records when the device is paired.
    pub fn device_pub(&self) -> [u8; 32] {
        self.signer.verifying_key().to_bytes()
    }

    /// The device-bound signing public key as a verifier.
    pub fn device_verifier(&self) -> ProvenanceVerifier {
        self.signer.verifying_key()
    }

    /// The recipient (X25519) public key the holder seals its share to.
    pub fn recipient_pub(&self) -> RecipientPublicKey {
        self.recipient.public()
    }

    /// The recipient (X25519) public key as 32 raw bytes.
    pub fn recipient_pub_bytes(&self) -> [u8; 32] {
        self.recipient.public().to_bytes()
    }

    /// Borrow the recipient keypair, to open a share the holder sealed to this
    /// device.
    pub fn recipient(&self) -> &RecipientKeypair {
        &self.recipient
    }

    /// Sign `context` under `label` with the device-bound signing key.
    pub(crate) fn sign_context(&self, label: &[u8], context: &[u8]) -> [u8; 64] {
        self.signer.sign_context(label, context)
    }
}
