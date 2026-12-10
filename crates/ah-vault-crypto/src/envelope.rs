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
//! ## Vault objects: format 2
//!
//! A **vault object** (a credential the vault stores and syncs) is sealed with
//! [`seal_object`] and opened with [`open_object`]. Both blobs of the object
//! carry an [`ObjectBinding`] in their associated data: the DEK wrap binds the
//! vault id, object id, version and tombstone flag, and the payload binds the
//! vault id, object id and tombstone flag. A relay that relabels an object, by
//! serving an old ciphertext under a newer version, moving it to another id or
//! vault, or replaying a tombstone, gets it refused. When the version or the KEK
//! changes but the content does not (a Team Key rewrap, a `409` retry),
//! [`rebind_object_dek`] re-wraps the DEK and leaves the payload as it is.
//! [`migrate_object`] re-seals a format-1 object at rest in format 2.
//!
//! The format-1 functions ([`seal_secret`], [`open_secret`], [`wrap_dek`],
//! [`unwrap_dek`], [`seal_with_envelope`], [`open_envelope`]) bind only constant
//! tags. They stay for key wraps that are not vault objects (the UMK, identity
//! keys, recovery paths) and for reading format-1 objects during migration. A
//! vault object written with them is exposed to every relay attack above.
//!
//! References:
//! - Envelope encryption: <https://docs.cloud.google.com/kms/docs/envelope-encryption>
//! - Object binding: `specs/Platform-Login-and-Credential-Sync.md` § "Object binding"

use crate::aead::{
    AeadAlg, DEFAULT_ALG, WireFormat, blob_alg, open, open_as, seal, seal_as, wire_format,
};
use crate::binding::ObjectBinding;
use crate::error::{CryptoError, Result};
use crate::key::{KEY_LEN, SymmetricKey};
use zeroize::{Zeroize, Zeroizing};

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
    dek_from_bytes(open(kek, wrapped, AAD_DEK_WRAP)?)
}

/// Turn the plaintext of a DEK wrap into the DEK, refusing any other length.
/// The plaintext buffer is zeroized whatever the outcome.
fn dek_from_bytes(bytes: Vec<u8>) -> Result<SymmetricKey> {
    let bytes = Zeroizing::new(bytes);
    if bytes.len() != KEY_LEN {
        return Err(CryptoError::MalformedInput(
            "unwrapped DEK has wrong length",
        ));
    }
    let mut arr = [0u8; KEY_LEN];
    arr.copy_from_slice(&bytes);
    let dek = SymmetricKey::from_bytes(arr);
    // `[u8; KEY_LEN]` is `Copy`, so the key holds its own copy: wipe this one.
    arr.zeroize();
    Ok(dek)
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

/// A format-2 vault object: its DEK wrapped under the KEK and its payload
/// sealed under the DEK, both bound to the object's [`ObjectBinding`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObjectEnvelope {
    /// The DEK sealed under the KEK (UMK or Team Key), bound to the vault id,
    /// object id, version and tombstone flag.
    pub wrapped_dek: Vec<u8>,
    /// The payload sealed under the DEK, bound to the vault id, object id and
    /// tombstone flag.
    pub sealed_secret: Vec<u8>,
}

/// Seal a vault object's `plaintext` in format 2 under a fresh DEK wrapped to
/// `kek`, bound to `binding`: the version it is written at, and whether it is a
/// tombstone. The payload uses the default AEAD backend.
pub fn seal_object(
    kek: &SymmetricKey,
    plaintext: &[u8],
    binding: &ObjectBinding<'_>,
) -> Result<ObjectEnvelope> {
    seal_object_with(DEFAULT_ALG, kek, plaintext, binding)
}

/// [`seal_object`] with an explicit AEAD backend for the payload. The DEK wrap
/// always uses the default backend, as [`wrap_dek`] does.
pub fn seal_object_with(
    alg: AeadAlg,
    kek: &SymmetricKey,
    plaintext: &[u8],
    binding: &ObjectBinding<'_>,
) -> Result<ObjectEnvelope> {
    // Encode (and so validate) the binding before any key is generated.
    let payload_ad = binding.payload_ad()?;
    let dek_wrap_ad = binding.dek_wrap_ad()?;
    let dek = generate_dek();
    let sealed_secret = seal_as(WireFormat::ObjectBound, alg, &dek, plaintext, &payload_ad)?;
    let wrapped_dek = seal_as(
        WireFormat::ObjectBound,
        DEFAULT_ALG,
        kek,
        dek.as_bytes(),
        &dek_wrap_ad,
    )?;
    Ok(ObjectEnvelope {
        wrapped_dek,
        sealed_secret,
    })
}

/// Open a format-2 vault object under the binding the reader expects: its own
/// vault id, the object id and version the relay served the object under (or
/// the version its file records, for an object at rest), and a tombstone flag.
///
/// Every mismatch (another version, id, vault or tombstone flag, a wrong KEK,
/// a tampered byte) fails as [`CryptoError::Decryption`], and so does an
/// object whose two blobs carry different `FORMAT` bytes, which is never
/// written. An object whose two blobs are both in format 1 is never opened as
/// a current object. If it opens under `kek` with the format-1 associated
/// data, it fails as [`CryptoError::LegacyFormat`] (it needs
/// [`migrate_object`]); otherwise it fails as [`CryptoError::Decryption`]. The
/// legacy verdict is thus authenticated: a relay that turns the `FORMAT` bytes
/// of a format-2 object back to `0x01` gets an integrity failure, not a
/// legacy object. A blob that is not a well-formed AEAD blob fails as
/// [`CryptoError::MalformedInput`] or [`CryptoError::UnsupportedAlgorithm`].
///
/// The tombstone flag travels only inside the ciphertext, so a reader that
/// does not know it opens as live first and then as a tombstone, and checks
/// that the payload agrees with the flag it opened under.
pub fn open_object(
    kek: &SymmetricKey,
    wrapped_dek: &[u8],
    sealed_secret: &[u8],
    binding: &ObjectBinding<'_>,
) -> Result<Vec<u8>> {
    match (wire_format(wrapped_dek)?, wire_format(sealed_secret)?) {
        (WireFormat::ObjectBound, WireFormat::ObjectBound) => {
            let dek = unwrap_object_dek(kek, wrapped_dek, binding)?;
            open_as(
                WireFormat::ObjectBound,
                &dek,
                sealed_secret,
                &binding.payload_ad()?,
            )
        }
        (WireFormat::Generic, WireFormat::Generic) => {
            // Authenticate the object as format 1 before calling it one. The
            // plaintext is checked only, never returned, and wiped on drop.
            let dek = unwrap_dek(kek, wrapped_dek)?;
            let _checked = Zeroizing::new(open_secret(&dek, sealed_secret)?);
            Err(CryptoError::LegacyFormat)
        }
        _ => Err(CryptoError::Decryption),
    }
}

/// Unwrap a format-2 DEK wrap under `binding`.
fn unwrap_object_dek(
    kek: &SymmetricKey,
    wrapped_dek: &[u8],
    binding: &ObjectBinding<'_>,
) -> Result<SymmetricKey> {
    dek_from_bytes(open_as(
        WireFormat::ObjectBound,
        kek,
        wrapped_dek,
        &binding.dek_wrap_ad()?,
    )?)
}

/// Re-wrap a format-2 object's DEK from `(old_kek, from)` to `(new_kek, to)`
/// without touching its payload: a Team Key rewrap after a member removal, or a
/// write retried at a new version after a `409`. Returns the new DEK wrap; the
/// payload (`sealed_secret`) stays byte-for-byte as it is.
///
/// `to` must bind the same vault id, object id and tombstone flag as `from`
/// ([`ObjectBinding::binds_same_payload`]), because the payload is bound to
/// them; otherwise this fails with [`CryptoError::InvalidParameter`] before
/// anything is unwrapped. The wrap must open under `old_kek` and `from`.
pub fn rebind_object_dek(
    old_kek: &SymmetricKey,
    new_kek: &SymmetricKey,
    wrapped_dek: &[u8],
    from: &ObjectBinding<'_>,
    to: &ObjectBinding<'_>,
) -> Result<Vec<u8>> {
    if !from.binds_same_payload(to) {
        return Err(CryptoError::InvalidParameter(
            "a DEK rebind keeps the vault id, object id and tombstone flag its payload is bound to",
        ));
    }
    let dek_wrap_ad = to.dek_wrap_ad()?;
    let dek = unwrap_object_dek(old_kek, wrapped_dek, from)?;
    seal_as(
        WireFormat::ObjectBound,
        DEFAULT_ALG,
        new_kek,
        dek.as_bytes(),
        &dek_wrap_ad,
    )
}

/// The outcome of [`migrate_object`].
#[derive(Debug)]
pub enum Migration {
    /// The object is already in format 2 and was left as it is. Nothing needs
    /// to be written.
    Current,
    /// The format-1 object, re-sealed in format 2. The caller writes it as the
    /// version its binding names.
    Resealed(ObjectEnvelope),
}

/// Migrate one vault object **at rest** from format 1 to format 2, idempotently.
///
/// - Both blobs in format 2: [`Migration::Current`], without opening anything.
///   Each ordinary [`open_object`] checks the object under the binding its
///   reader expects.
/// - Both blobs in format 1: the object is opened with the format-1 associated
///   data, and `binding_for` is called once with the (authenticated)
///   plaintext. It returns the binding to seal the object under, or an error,
///   which the migration returns without sealing anything. The vault checks
///   there that the payload names this object, and returns the vault id, the
///   object id, the payload's tombstone flag and the version: the ledger's
///   version + 1 for an object the ledger holds, 0 for one it does not. The
///   plaintext is then sealed afresh with [`seal_object_with`] (a fresh DEK
///   wrapped to the same `kek`, and the payload's own AEAD backend), and
///   zeroized.
/// - One blob in each format: [`CryptoError::Decryption`], as in
///   [`open_object`]; no object is written that way.
///
/// The migration certifies what it is given: a format-1 object carries no
/// labels to check, so it ends up bound to whatever `binding_for` returns. It
/// is for the vault's own objects at rest, and for a format-1 object its user
/// explicitly adopts from the relay. [`open_object`] refuses every other
/// format-1 object, because re-sealing it would let the relay pick the version
/// that ciphertext ends up bound to.
pub fn migrate_object<'b>(
    kek: &SymmetricKey,
    wrapped_dek: &[u8],
    sealed_secret: &[u8],
    binding_for: impl FnOnce(&[u8]) -> Result<ObjectBinding<'b>>,
) -> Result<Migration> {
    match (wire_format(wrapped_dek)?, wire_format(sealed_secret)?) {
        (WireFormat::ObjectBound, WireFormat::ObjectBound) => Ok(Migration::Current),
        (WireFormat::Generic, WireFormat::Generic) => {
            let alg = blob_alg(sealed_secret)?;
            let dek = unwrap_dek(kek, wrapped_dek)?;
            let plaintext = Zeroizing::new(open_secret(&dek, sealed_secret)?);
            let binding = binding_for(&plaintext)?;
            Ok(Migration::Resealed(seal_object_with(
                alg, kek, &plaintext, &binding,
            )?))
        }
        _ => Err(CryptoError::Decryption),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
