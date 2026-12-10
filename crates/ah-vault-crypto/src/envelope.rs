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
//! vault id, object id, version and tombstone flag and the digest of the
//! payload blob, and the payload binds the vault id, object id and tombstone
//! flag. A relay that relabels an object, by serving an old ciphertext under a
//! newer version, moving it to another id or vault, or replaying a tombstone,
//! gets it refused, and a party that knows a DEK cannot make another payload
//! open under the object's DEK wrap. When the version or the KEK changes but
//! the content does not (a Team Key rewrap, a `409` retry),
//! [`rebind_object_dek`] re-wraps the DEK and leaves the payload as it is.
//! [`migrate_object`] re-seals a format-1 object at rest in format 2 only while
//! the explicit migration step of its vault runs (its format marker,
//! [`crate::vault_format`], says so), and refuses on every other verdict;
//! [`adopt_object`] takes a format-1 object over, one at a time, on its user's
//! explicit request.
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
use crate::binding::{ObjectBinding, PAYLOAD_DIGEST_LEN, payload_digest};
use crate::error::{CryptoError, Result};
use crate::key::{KEY_LEN, SymmetricKey};
use crate::vault_format::MarkerVerdict;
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
    /// object id, version and tombstone flag, and to the digest of
    /// `sealed_secret` ([`payload_digest`]).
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
///
/// The payload is sealed first, so that the DEK wrap can bind its digest.
pub fn seal_object_with(
    alg: AeadAlg,
    kek: &SymmetricKey,
    plaintext: &[u8],
    binding: &ObjectBinding<'_>,
) -> Result<ObjectEnvelope> {
    // Encode (and so validate) the binding before any key is generated.
    let payload_ad = binding.payload_ad()?;
    let dek = generate_dek();
    let sealed_secret = seal_as(WireFormat::ObjectBound, alg, &dek, plaintext, &payload_ad)?;
    let wrapped_dek = wrap_object_dek(kek, &dek, binding, &payload_digest(&sealed_secret))?;
    Ok(ObjectEnvelope {
        wrapped_dek,
        sealed_secret,
    })
}

/// Open a format-2 vault object under the binding the reader expects, built
/// from values the reader holds and never from the served object: its own
/// vault id, the object id it asked for (the request path or the listing
/// entry), the version the listing names (or the version its file records, for
/// an object at rest), and a tombstone flag.
///
/// Every mismatch (another version, id, vault or tombstone flag, a payload
/// other than the one the DEK wrap was written with, a wrong KEK, a tampered
/// byte) fails as [`CryptoError::Decryption`], and so does an object whose two
/// blobs carry different `FORMAT` bytes, which is never written. An object
/// whose two blobs are both in format 1 is never opened as a current object.
/// If it opens under `kek` with the format-1 associated data, it fails as
/// [`CryptoError::LegacyFormat`]: a device that has not migrated the vault
/// reads it with the format-1 functions, and one that has refuses it as a
/// format downgrade. Otherwise it fails as [`CryptoError::Decryption`]. The
/// legacy verdict is thus authenticated: a relay that turns the `FORMAT` bytes
/// of a format-2 object back to `0x01` gets an integrity failure, not a legacy
/// object. A blob that is not a well-formed AEAD blob fails as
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
            let dek = unwrap_object_dek(kek, wrapped_dek, binding, &payload_digest(sealed_secret))?;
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

/// Wrap `dek` in format 2 under `binding`, next to the payload whose digest is
/// `digest`.
fn wrap_object_dek(
    kek: &SymmetricKey,
    dek: &SymmetricKey,
    binding: &ObjectBinding<'_>,
    digest: &[u8; PAYLOAD_DIGEST_LEN],
) -> Result<Vec<u8>> {
    seal_as(
        WireFormat::ObjectBound,
        DEFAULT_ALG,
        kek,
        dek.as_bytes(),
        &binding.dek_wrap_ad(digest)?,
    )
}

/// Unwrap a format-2 DEK wrap under `binding`, next to the payload whose digest
/// is `digest`.
fn unwrap_object_dek(
    kek: &SymmetricKey,
    wrapped_dek: &[u8],
    binding: &ObjectBinding<'_>,
    digest: &[u8; PAYLOAD_DIGEST_LEN],
) -> Result<SymmetricKey> {
    dek_from_bytes(open_as(
        WireFormat::ObjectBound,
        kek,
        wrapped_dek,
        &binding.dek_wrap_ad(digest)?,
    )?)
}

/// Re-wrap a format-2 object's DEK from `(old_kek, from)` to `(new_kek, to)`
/// without touching its payload: a Team Key rewrap after a member removal, or a
/// write retried at a new version after a `409`. Returns the new DEK wrap; the
/// payload (`sealed_secret`) stays byte-for-byte as it is, and the new wrap
/// binds its digest as the old one did.
///
/// `to` must bind the same vault id, object id and tombstone flag as `from`
/// ([`ObjectBinding::binds_same_payload`]), because the payload is bound to
/// them; otherwise this fails with [`CryptoError::InvalidParameter`] before
/// anything is unwrapped. The wrap must open under `old_kek` and `from` next to
/// `sealed_secret`; a wrap in any other format, or written next to another
/// payload, fails as [`CryptoError::Decryption`].
pub fn rebind_object_dek(
    old_kek: &SymmetricKey,
    new_kek: &SymmetricKey,
    wrapped_dek: &[u8],
    sealed_secret: &[u8],
    from: &ObjectBinding<'_>,
    to: &ObjectBinding<'_>,
) -> Result<Vec<u8>> {
    if !from.binds_same_payload(to) {
        return Err(CryptoError::InvalidParameter(
            "a DEK rebind keeps the vault id, object id and tombstone flag its payload is bound to",
        ));
    }
    let digest = payload_digest(sealed_secret);
    let dek = unwrap_object_dek(old_kek, wrapped_dek, from, &digest)?;
    wrap_object_dek(new_kek, &dek, to, &digest)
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

/// Migrate one vault object **at rest** from format 1 to format 2,
/// idempotently, as part of the explicit migration step of its vault
/// (`specs/Platform-Login-and-Credential-Sync.md` § "Object binding", "The
/// migration step"). The step writes the vault's running format marker
/// ([`crate::vault_format::seal_format_marker`] with
/// [`crate::vault_format::MigrationStep::Running`]) durably, re-seals every
/// format-1 object the device holds, and then writes the completed marker once
/// the re-sealed files and their ledger records are durable. It never runs on
/// unlock or on sight of an object.
///
/// `verdict` is what the device's format marker says about the vault
/// ([`crate::vault_format::read_format_marker`]):
///
/// - Both blobs in format 2: [`Migration::Current`], without opening anything,
///   whatever the verdict. Each ordinary [`open_object`] checks the object
///   under the binding its reader expects.
/// - Both blobs in format 1, while the step runs
///   ([`MarkerVerdict::Migrating`]: the step's first run, or its resumption
///   after an interruption): the object is opened with the format-1
///   associated data, and `binding_for` is called once with the
///   (authenticated) plaintext. It returns the binding to seal the object
///   under, or an error, which the migration returns without sealing
///   anything. The vault checks there that the payload names this object, and
///   returns the vault id, the object id, the payload's tombstone flag and the
///   version: the ledger's version + 1 for an object the ledger holds, 0 for
///   one it does not. The plaintext is then sealed afresh with
///   [`seal_object_with`] (a fresh DEK wrapped to the same `kek`, and the
///   payload's own AEAD backend), and zeroized.
/// - Both blobs in format 1, before the step has started
///   ([`MarkerVerdict::NotMigrated`]): [`CryptoError::InvalidParameter`]. The
///   step starts by writing its running marker, so that an interruption
///   leaves the vault in format 2 rather than in a mix the device would still
///   write format 1 to.
/// - Both blobs in format 1, on every other verdict
///   ([`MarkerVerdict::Migrated`], and the fail-closed
///   [`MarkerVerdict::Missing`] and [`MarkerVerdict::Invalid`]):
///   [`CryptoError::FormatDowngrade`]. Nothing is opened, `binding_for` is not
///   called and nothing is sealed. After the step, or on a device that may
///   have run it and lost its marker, a format-1 object at rest may have been
///   put there by something else (an older release, or a relay it pulled
///   from); re-running the step must not certify it. Only [`adopt_object`]
///   takes one over, on its user's explicit request.
/// - One blob in each format: [`CryptoError::Decryption`], as in
///   [`open_object`]; no object is written that way.
///
/// The step certifies what it is given: a format-1 object carries no labels to
/// check, so it ends up bound to whatever `binding_for` returns. That is why
/// it runs only when its user asks, and only while its running marker says it
/// runs.
pub fn migrate_object<'b>(
    kek: &SymmetricKey,
    wrapped_dek: &[u8],
    sealed_secret: &[u8],
    verdict: MarkerVerdict,
    binding_for: impl FnOnce(&[u8]) -> Result<ObjectBinding<'b>>,
) -> Result<Migration> {
    match (wire_format(wrapped_dek)?, wire_format(sealed_secret)?) {
        (WireFormat::ObjectBound, WireFormat::ObjectBound) => Ok(Migration::Current),
        (WireFormat::Generic, WireFormat::Generic) => match verdict {
            MarkerVerdict::Migrating => {
                reseal_format_1(kek, wrapped_dek, sealed_secret, binding_for)
                    .map(Migration::Resealed)
            }
            MarkerVerdict::NotMigrated => Err(CryptoError::InvalidParameter(
                "the migration step starts by writing its running format marker",
            )),
            MarkerVerdict::Migrated | MarkerVerdict::Missing | MarkerVerdict::Invalid => {
                Err(CryptoError::FormatDowngrade)
            }
        },
        _ => Err(CryptoError::Decryption),
    }
}

/// Adopt one format-1 object, on its user's explicit request
/// (`specs/Platform-Login-and-Credential-Sync.md` § "Object binding",
/// "Adopting a format-1 object"): open it with the format-1 associated data,
/// let `binding_for` check the plaintext and return the binding, and seal it
/// afresh in format 2, as [`migrate_object`] does. The object is one that
/// only the relay still holds (bound at the relay's version + 1, never below
/// the floor), or one found at rest after the migration step, including on a
/// device whose marker fails closed (bound at the ledger's version + 1).
///
/// It is the one path that takes a format-1 object over once the vault is
/// migrated or treated as migrated, so the caller asks its user first, naming
/// the object and the version it was found at, and logs each confirmation. A
/// pair already in format 2 is not adopted ([`CryptoError::InvalidParameter`]:
/// open it with [`open_object`]), and a pair in two formats fails as
/// [`CryptoError::Decryption`].
pub fn adopt_object<'b>(
    kek: &SymmetricKey,
    wrapped_dek: &[u8],
    sealed_secret: &[u8],
    binding_for: impl FnOnce(&[u8]) -> Result<ObjectBinding<'b>>,
) -> Result<ObjectEnvelope> {
    match (wire_format(wrapped_dek)?, wire_format(sealed_secret)?) {
        (WireFormat::Generic, WireFormat::Generic) => {
            reseal_format_1(kek, wrapped_dek, sealed_secret, binding_for)
        }
        (WireFormat::ObjectBound, WireFormat::ObjectBound) => Err(CryptoError::InvalidParameter(
            "only a format-1 object is adopted; a format-2 object is opened under its binding",
        )),
        _ => Err(CryptoError::Decryption),
    }
}

/// Open a format-1 pair with the format-1 associated data, ask `binding_for`
/// for its binding, and seal the plaintext afresh in format 2 with the
/// payload's own AEAD backend. The plaintext is zeroized on every path.
fn reseal_format_1<'b>(
    kek: &SymmetricKey,
    wrapped_dek: &[u8],
    sealed_secret: &[u8],
    binding_for: impl FnOnce(&[u8]) -> Result<ObjectBinding<'b>>,
) -> Result<ObjectEnvelope> {
    let alg = blob_alg(sealed_secret)?;
    let dek = unwrap_dek(kek, wrapped_dek)?;
    let plaintext = Zeroizing::new(open_secret(&dek, sealed_secret)?);
    let binding = binding_for(&plaintext)?;
    seal_object_with(alg, kek, &plaintext, &binding)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// A fresh log file for one unit test, under
    /// `<target dir>/test-logs/ah-vault-crypto-unit/` (AGENTS.md, "Test writing
    /// guidelines"); assertion messages name it, so a failure points at it.
    fn test_log(name: &str) -> (std::fs::File, std::path::PathBuf) {
        let dir = std::env::var_os("CARGO_TARGET_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| {
                std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target")
            })
            .join("test-logs")
            .join("ah-vault-crypto-unit");
        std::fs::create_dir_all(&dir).unwrap();
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = dir.join(format!("{name}-{}-{nanos}.log", std::process::id()));
        (std::fs::File::create(&path).unwrap(), path)
    }

    /// A party that knows an object's DEK but not the KEK (a member removed
    /// from a team: it opened the object before, and a Team Key rewrap keeps
    /// the DEK) seals another payload under that DEK with the object's payload
    /// binding. The forged payload is well-formed, but the object's DEK wrap
    /// binds the digest of the payload it was written with, so the forgery is
    /// refused next to the wrap, at the wrap's version and after the wrap is
    /// rebound to the new Team Key and the next version, and no wrap can be
    /// rebound next to it.
    #[test]
    fn test_object_dek_knower_cannot_open_another_payload_under_the_wrap() {
        let (mut log, path) = test_log("dek_knower_forgery");
        let real: &[u8] = br#"{"api_key":"sk-real"}"#;
        let forged_plaintext: &[u8] = br#"{"api_key":"sk-attacker"}"#;
        let old_team_key = SymmetricKey::generate();
        let new_team_key = SymmetricKey::generate();
        let at_3 = ObjectBinding::live(b"team:ops", b"acct_work_claude", 3);
        let at_4 = at_3.at_version(4);
        let object = seal_object(&old_team_key, real, &at_3).unwrap();

        // What the removed member learned while it was a member.
        let dek = unwrap_object_dek(
            &old_team_key,
            &object.wrapped_dek,
            &at_3,
            &payload_digest(&object.sealed_secret),
        )
        .unwrap();
        let payload_ad = at_3.payload_ad().unwrap();
        let forged = seal_as(
            WireFormat::ObjectBound,
            DEFAULT_ALG,
            &dek,
            forged_plaintext,
            &payload_ad,
        )
        .unwrap();
        // Control: the forgery is a well-formed payload of this object.
        assert_eq!(
            open_as(WireFormat::ObjectBound, &dek, &forged, &payload_ad).unwrap(),
            forged_plaintext
        );

        let next_to_wrap = open_object(&old_team_key, &object.wrapped_dek, &forged, &at_3);
        writeln!(
            log,
            "forged payload next to the v3 wrap: {:?}",
            next_to_wrap.as_ref().map(|p| String::from_utf8_lossy(p).into_owned())
        )
        .unwrap();
        assert!(
            matches!(next_to_wrap, Err(CryptoError::Decryption)),
            "a DEK knower's payload opened under the object's wrap; log: {}",
            path.display()
        );

        // The Team Key rotation after the removal rebinds the wrap; the DEK
        // stays, and so does the digest of the real payload.
        let rewrapped = rebind_object_dek(
            &old_team_key,
            &new_team_key,
            &object.wrapped_dek,
            &object.sealed_secret,
            &at_3,
            &at_4,
        )
        .unwrap();
        assert_eq!(
            open_object(&new_team_key, &rewrapped, &object.sealed_secret, &at_4).unwrap(),
            real
        );
        let after_rotation = open_object(&new_team_key, &rewrapped, &forged, &at_4);
        writeln!(
            log,
            "forged payload next to the rotated v4 wrap: {:?}",
            after_rotation.as_ref().map(|p| String::from_utf8_lossy(p).into_owned())
        )
        .unwrap();
        assert!(
            matches!(after_rotation, Err(CryptoError::Decryption)),
            "a DEK knower's payload opened under the rotated wrap; log: {}",
            path.display()
        );
        let rebound_next_to_forgery = rebind_object_dek(
            &new_team_key,
            &new_team_key,
            &rewrapped,
            &forged,
            &at_4,
            &at_4.at_version(5),
        );
        writeln!(
            log,
            "rebind next to the forgery: {:?}",
            rebound_next_to_forgery.as_ref().map(|_| ())
        )
        .unwrap();
        assert!(
            matches!(rebound_next_to_forgery, Err(CryptoError::Decryption)),
            "a wrap was rebound next to a forged payload; log: {}",
            path.display()
        );
        writeln!(log, "PASS").unwrap();
    }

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
