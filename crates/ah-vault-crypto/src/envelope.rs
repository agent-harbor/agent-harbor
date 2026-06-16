// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Envelope encryption with per-secret data keys.
//!
//! Envelope encryption is the core design decision of the vault: every secret
//! is sealed under its own fresh **Data Encryption Key (DEK)**, and the DEK is
//! itself sealed ("wrapped") under a longer-lived **Key Encryption Key (KEK)**
//! — the User Master Key for personal secrets, or a Team Key for shared ones.
//!
//! This makes sharing and rotation cheap:
//! - share a secret = re-wrap one DEK to a new recipient;
//! - rotate a secret = new DEK + re-encrypt just that one object.
//!
//! Both the secret-under-DEK and the DEK-under-KEK operations use the
//! key-committing AEAD from [`crate::aead`], so the whole envelope inherits
//! key-commitment and tamper detection. The wrap step binds a domain-separation
//! AAD so a wrapped DEK can never be mistaken for a sealed secret.
//!
//! References:
//! - Envelope encryption: <https://docs.cloud.google.com/kms/docs/envelope-encryption>

use crate::aead::{AeadAlg, DEFAULT_ALG, open, seal};
use crate::error::Result;
use crate::key::{KEY_LEN, SymmetricKey};

/// AAD tag distinguishing a wrapped-DEK blob from a sealed-secret blob.
const AAD_DEK_WRAP: &[u8] = b"AH/vault/dek-wrap/v1";
/// AAD tag for a sealed secret payload.
const AAD_SECRET: &[u8] = b"AH/vault/secret/v1";

/// Generate a fresh per-secret DEK.
pub fn generate_dek() -> SymmetricKey {
    SymmetricKey::generate()
}

/// Seal a secret's plaintext under its DEK. The returned blob is the
/// self-describing AEAD ciphertext of the secret.
pub fn seal_secret(dek: &SymmetricKey, plaintext: &[u8]) -> Result<Vec<u8>> {
    seal(DEFAULT_ALG, dek, plaintext, AAD_SECRET)
}

/// Open a secret previously sealed with [`seal_secret`].
pub fn open_secret(dek: &SymmetricKey, sealed: &[u8]) -> Result<Vec<u8>> {
    open(dek, sealed, AAD_SECRET)
}

/// Wrap a DEK under a KEK (the UMK or a Team Key). The DEK's 32 raw bytes are
/// the plaintext of a key-committing AEAD seal under the KEK.
pub fn wrap_dek(kek: &SymmetricKey, dek: &SymmetricKey) -> Result<Vec<u8>> {
    seal(DEFAULT_ALG, kek, dek.as_bytes(), AAD_DEK_WRAP)
}

/// Unwrap a DEK previously wrapped with [`wrap_dek`]. Fails (returns
/// [`crate::error::CryptoError::Decryption`]) under the wrong KEK or on tamper.
pub fn unwrap_dek(kek: &SymmetricKey, wrapped: &[u8]) -> Result<SymmetricKey> {
    let bytes = open(kek, wrapped, AAD_DEK_WRAP)?;
    if bytes.len() != KEY_LEN {
        return Err(crate::error::CryptoError::MalformedInput(
            "unwrapped DEK has wrong length",
        ));
    }
    let mut arr = [0u8; KEY_LEN];
    arr.copy_from_slice(&bytes);
    Ok(SymmetricKey::from_bytes(arr))
}

/// Convenience: a full envelope. Seal `plaintext` under a fresh DEK, then wrap
/// that DEK under `kek`. Returns `(wrapped_dek, sealed_secret)`.
pub fn seal_with_envelope(kek: &SymmetricKey, plaintext: &[u8]) -> Result<(Vec<u8>, Vec<u8>)> {
    let dek = generate_dek();
    let sealed = seal_secret(&dek, plaintext)?;
    let wrapped = wrap_dek(kek, &dek)?;
    Ok((wrapped, sealed))
}

/// Convenience: open a full envelope produced by [`seal_with_envelope`].
pub fn open_envelope(
    kek: &SymmetricKey,
    wrapped_dek: &[u8],
    sealed_secret: &[u8],
) -> Result<Vec<u8>> {
    let dek = unwrap_dek(kek, wrapped_dek)?;
    open_secret(&dek, sealed_secret)
}

/// Allow callers to choose the AEAD backend explicitly for the secret payload
/// (e.g. AES-256-GCM on AES-NI hardware) while keeping the envelope API.
pub fn seal_secret_with(alg: AeadAlg, dek: &SymmetricKey, plaintext: &[u8]) -> Result<Vec<u8>> {
    seal(alg, dek, plaintext, AAD_SECRET)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::CryptoError;

    /// Round-trip a secret through the per-secret-DEK envelope and prove that
    /// the wrong KEK cannot unwrap the DEK (so the secret stays sealed).
    #[test]
    fn test_envelope_roundtrip_per_secret_dek() {
        let kek = SymmetricKey::generate();
        let plaintext = b"sk-agent-token-abc123";

        let (wrapped_dek, sealed) = seal_with_envelope(&kek, plaintext).unwrap();

        // Correct KEK reconstructs the DEK and the plaintext.
        let recovered = open_envelope(&kek, &wrapped_dek, &sealed).unwrap();
        assert_eq!(recovered, plaintext);

        // Each secret gets a distinct DEK: two seals of the same plaintext under
        // the same KEK produce different wrapped DEKs and different ciphertexts.
        let (wrapped_dek2, sealed2) = seal_with_envelope(&kek, plaintext).unwrap();
        assert_ne!(wrapped_dek, wrapped_dek2);
        assert_ne!(sealed, sealed2);

        // The wrong KEK cannot unwrap the DEK.
        let wrong_kek = SymmetricKey::generate();
        assert!(matches!(
            unwrap_dek(&wrong_kek, &wrapped_dek),
            Err(CryptoError::Decryption)
        ));
        assert!(matches!(
            open_envelope(&wrong_kek, &wrapped_dek, &sealed),
            Err(CryptoError::Decryption)
        ));

        // A wrapped-DEK blob must not open as a secret (domain separation via AAD).
        let dek = unwrap_dek(&kek, &wrapped_dek).unwrap();
        assert!(open_secret(&dek, &wrapped_dek).is_err());
    }
}
