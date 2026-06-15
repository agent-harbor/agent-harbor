// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! X25519 recipient wrapping (libsodium "sealed box" style).
//!
//! Wraps a symmetric key (a DEK, the UMK, a Team Key, …) to an X25519 *public*
//! key so that only the holder of the matching *private* key can unwrap it. This
//! is how the vault delivers keys to devices and team members without the
//! sender needing the recipient's secret.
//!
//! Construction (mirrors libsodium `crypto_box_seal`):
//! 1. Generate an ephemeral X25519 keypair `(e, E)`.
//! 2. Compute the X25519 shared secret `s = DH(e, recipient_pub)`.
//! 3. Derive a 256-bit wrapping key
//!    `k = HKDF-SHA-256(salt = E || recipient_pub, ikm = s, info = "AH/vault/wrap/v1")`.
//!    Binding both public keys into the salt domain-separates per recipient and
//!    matches the sealed-box "nonce = blake2b(E || recipient_pub)" idea.
//! 4. Seal the key bytes under `k` with the key-committing AEAD, using the
//!    recipient public key as AAD.
//! 5. Output `E || aead_blob`. The recipient recomputes `s = DH(recipient_priv,
//!    E)` and the same `k`, then opens.
//!
//! Forward secrecy of the *wrapping* comes from the fresh ephemeral key per
//! wrap; the wrapped key itself is long-lived by design.
//!
//! References:
//! - libsodium sealed boxes: <https://doc.libsodium.org/public-key_cryptography/sealed_boxes>
//! - X25519: <https://www.rfc-editor.org/info/rfc7748>

use crate::aead::{DEFAULT_ALG, open, seal};
use crate::error::{CryptoError, Result};
use crate::hkdf_util::{INFO_WRAP, hkdf_sha256};
use crate::key::{KEY_LEN, SymmetricKey};
use rand_core::OsRng;
use x25519_dalek::{PublicKey, StaticSecret};

/// An X25519 recipient keypair. The secret is zeroized on drop by `x25519-dalek`.
pub struct RecipientKeypair {
    secret: StaticSecret,
    public: PublicKey,
}

impl RecipientKeypair {
    /// Generate a fresh X25519 recipient keypair.
    pub fn generate() -> Self {
        let secret = StaticSecret::random_from_rng(OsRng);
        let public = PublicKey::from(&secret);
        Self { secret, public }
    }

    /// Reconstruct from raw 32-byte secret-key bytes.
    pub fn from_secret_bytes(bytes: [u8; 32]) -> Self {
        let secret = StaticSecret::from(bytes);
        let public = PublicKey::from(&secret);
        Self { secret, public }
    }

    /// The recipient's public key, safe to publish.
    pub fn public(&self) -> RecipientPublicKey {
        RecipientPublicKey(self.public)
    }
}

/// A recipient public key (32 bytes) that keys may be wrapped to.
#[derive(Clone, Copy, Debug)]
pub struct RecipientPublicKey(PublicKey);

impl RecipientPublicKey {
    /// Construct from raw bytes.
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(PublicKey::from(bytes))
    }

    /// Raw 32-byte encoding.
    pub fn to_bytes(self) -> [u8; 32] {
        *self.0.as_bytes()
    }
}

fn derive_wrap_key(
    ephemeral_pub: &[u8; 32],
    recipient_pub: &[u8; 32],
    shared: &[u8; 32],
) -> Result<SymmetricKey> {
    let mut salt = [0u8; 64];
    salt[..32].copy_from_slice(ephemeral_pub);
    salt[32..].copy_from_slice(recipient_pub);
    let okm = hkdf_sha256::<KEY_LEN>(&salt, shared, INFO_WRAP)?;
    Ok(SymmetricKey::from_bytes(okm))
}

/// Wrap `key` to `recipient`'s public key. Returns `ephemeral_pub(32) || aead_blob`.
pub fn wrap_to_recipient(recipient: &RecipientPublicKey, key: &SymmetricKey) -> Result<Vec<u8>> {
    let ephemeral = StaticSecret::random_from_rng(OsRng);
    let ephemeral_pub = PublicKey::from(&ephemeral);
    let shared = ephemeral.diffie_hellman(&recipient.0);

    let wrap_key = derive_wrap_key(
        ephemeral_pub.as_bytes(),
        recipient.0.as_bytes(),
        shared.as_bytes(),
    )?;

    // Bind the recipient public key as AAD so a blob cannot be re-targeted.
    let blob = seal(
        DEFAULT_ALG,
        &wrap_key,
        key.as_bytes(),
        recipient.0.as_bytes(),
    )?;

    let mut out = Vec::with_capacity(32 + blob.len());
    out.extend_from_slice(ephemeral_pub.as_bytes());
    out.extend_from_slice(&blob);
    Ok(out)
}

/// Unwrap a key produced by [`wrap_to_recipient`] using the recipient's private
/// key. Fails under any other private key or on tamper.
pub fn unwrap_with_recipient(recipient: &RecipientKeypair, wrapped: &[u8]) -> Result<SymmetricKey> {
    if wrapped.len() < 32 {
        return Err(CryptoError::MalformedInput(
            "wrapped blob missing ephemeral key",
        ));
    }
    let mut ephemeral_pub = [0u8; 32];
    ephemeral_pub.copy_from_slice(&wrapped[..32]);
    let aead_blob = &wrapped[32..];

    let recipient_pub = *recipient.public.as_bytes();
    let shared = recipient.secret.diffie_hellman(&PublicKey::from(ephemeral_pub));

    let wrap_key = derive_wrap_key(&ephemeral_pub, &recipient_pub, shared.as_bytes())?;

    let bytes = open(&wrap_key, aead_blob, &recipient_pub)?;
    if bytes.len() != KEY_LEN {
        return Err(CryptoError::MalformedInput(
            "unwrapped key has wrong length",
        ));
    }
    let mut arr = [0u8; KEY_LEN];
    arr.copy_from_slice(&bytes);
    Ok(SymmetricKey::from_bytes(arr))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A DEK wrapped to a public key unwraps only with the matching private key;
    /// any other private key fails, and a tampered byte fails.
    #[test]
    fn test_x25519_wrap_unwrap_roundtrip() {
        let alice = RecipientKeypair::generate();
        let bob = RecipientKeypair::generate();
        let dek = SymmetricKey::generate();

        let wrapped = wrap_to_recipient(&alice.public(), &dek).unwrap();

        // Alice (the intended recipient) recovers the exact DEK.
        let unwrapped = unwrap_with_recipient(&alice, &wrapped).unwrap();
        assert_eq!(unwrapped.as_bytes(), dek.as_bytes());

        // Bob, a different recipient, cannot unwrap.
        assert!(unwrap_with_recipient(&bob, &wrapped).is_err());

        // Each wrap uses a fresh ephemeral key, so two wraps differ.
        let wrapped2 = wrap_to_recipient(&alice.public(), &dek).unwrap();
        assert_ne!(wrapped, wrapped2);
        assert_eq!(
            unwrap_with_recipient(&alice, &wrapped2).unwrap().as_bytes(),
            dek.as_bytes()
        );

        // Any single tampered byte (ephemeral key or ciphertext) is rejected.
        for i in 0..wrapped.len() {
            let mut t = wrapped.clone();
            t[i] ^= 0x01;
            assert!(
                unwrap_with_recipient(&alice, &t).is_err(),
                "tamper at byte {i} should fail"
            );
        }
    }
}
