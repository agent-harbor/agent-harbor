// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Error types for the local vault model.
//!
//! Every fallible operation returns [`VaultError`]; no function in this crate
//! panics, unwraps, or expects on attacker- or caller-influenced input. Crypto
//! failures from [`ah_vault_crypto`] are wrapped transparently so a caller can
//! still distinguish "wrong passphrase / wrong key" (a `Crypto` decryption
//! failure) from an I/O or parse problem.

use std::path::PathBuf;
use thiserror::Error;

/// The result type used throughout this crate.
pub type Result<T> = core::result::Result<T, VaultError>;

/// Errors produced by the local vault.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum VaultError {
    /// A cryptographic primitive failed. A `Crypto(Decryption)` here means a
    /// wrong passphrase / wrong UMK / tampered blob (the crypto layer keeps the
    /// reason deliberately opaque to avoid a decryption oracle).
    #[error("vault crypto error: {0}")]
    Crypto(#[from] ah_vault_crypto::CryptoError),

    /// A filesystem operation failed.
    #[error("vault I/O error at {path}: {source}")]
    Io {
        /// The path being operated on when the error occurred.
        path: PathBuf,
        /// The underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// A JSON (object header / payload) (de)serialization failed.
    #[error("vault JSON error: {0}")]
    Json(#[from] serde_json::Error),

    /// A TOML (sync-state) serialization failed.
    #[error("vault sync-state serialize error: {0}")]
    TomlSer(#[from] toml::ser::Error),

    /// A TOML (sync-state) deserialization failed.
    #[error("vault sync-state parse error: {0}")]
    TomlDe(#[from] toml::de::Error),

    /// The vault is not initialized at the expected location (no `umk.json`).
    /// This is the "logged-out" sentinel: callers treat it as "no vault present"
    /// and fall back to the plain local registry behavior.
    #[error("no vault present (not logged in)")]
    NoVault,

    /// A vault already exists where creation was requested.
    #[error("vault already exists")]
    AlreadyExists,

    /// The session is locked (no unlocked UMK is cached); unlock first.
    #[error("vault session is locked")]
    Locked,

    /// A stored blob/header was structurally invalid (version mismatch, bad
    /// length, unknown format), independent of any key.
    #[error("malformed vault data: {0}")]
    Malformed(&'static str),

    /// A requested vault object id does not exist on disk.
    #[error("vault object not found: {0}")]
    ObjectNotFound(String),

    /// A device enrollment was rejected because the operator-confirmed
    /// fingerprint did not match the fingerprint of the enrolling device's
    /// public keys (a possible key-substitution attack by the relay/server).
    #[error("device fingerprint mismatch: refusing to wrap the UMK to an unverified key")]
    FingerprintMismatch,

    /// A device id was referenced that is not present in the roster.
    #[error("device not found in roster: {0}")]
    DeviceNotFound(String),

    /// An operation that requires this host to be an enrolled device was
    /// attempted, but no local device identity exists (`this-device.json`).
    #[error("this host is not an enrolled vault device")]
    NotADevice,

    /// A device operation would leave the vault with no devices (e.g. revoking
    /// the last remaining device), which is refused.
    #[error("refusing to revoke the last remaining device")]
    LastDevice,

    /// An OS keystore (Keychain / Credential Manager / Secret Service / kernel
    /// keyring) operation failed (no backend configured, access denied, or the
    /// stored entry was missing/corrupt). The string is a non-secret reason.
    #[error("OS keystore unlock backend error: {0}")]
    Keystore(String),

    /// A requested unlock backend is not available on this host (e.g. `tpm`
    /// without TPM hardware/libraries, or `passkey` without an authenticator),
    /// or the binary was built without the feature that provides it.
    #[error("unlock backend unavailable: {0}")]
    BackendUnavailable(&'static str),

    /// A TPM 2.0 operation failed (sealing/unsealing, or no TPM/TCTI present).
    /// The string is a non-secret reason.
    #[error("TPM unlock backend error: {0}")]
    Tpm(String),

    /// The requested unlock-method configuration violates the co-enrollment
    /// policy: a hardware-only path (passkey-PRF, and likewise a recovery
    /// shard) must always be co-enrolled with a non-hardware fallback
    /// (passphrase or recovery key), otherwise a lost authenticator would make
    /// the vault permanently unrecoverable (design §"Decryption Configuration").
    #[error("unlock policy violation: {0}")]
    UnlockPolicy(&'static str),

    /// WebAuthn **RP-ID separation** was violated (TPWI M9): a credential was
    /// registered under the wrong RP ID for its role, an origin tried to assert
    /// an RP ID that is not a registrable domain suffix of its effective domain,
    /// one credential was claimed for both the vault-unlock and the
    /// authorization role, or `local_device_secret` was requested for a
    /// non-vault RP ID. The string is a non-secret explanation naming both
    /// sides.
    #[error("RP-ID separation violation: {0}")]
    RpIdSeparation(String),

    /// A PRF output did not come from where it claimed (TPWI M9): a different
    /// ceremony purpose, a different credential, or authorization-flow material
    /// offered to the vault-unlock derivation.
    #[error("PRF provenance violation: {0}")]
    PrfProvenance(String),

    /// Unlock-critical code is running in a client root **AH can replace**
    /// (TPWI M9, deliverables 3 and 5): server-delivered web code on any AH
    /// origin, including `vault.agent-harbor.com` itself. Such a root may
    /// neither obtain `local_device_secret` nor handle the unlocked UMK.
    #[error("replaceable client root: {0}")]
    ReplaceableClientRoot(String),

    /// The `local_device_secret` source returned a degenerate constant block
    /// (TPWI M9), which would silently collapse the two-factor combiner back to
    /// the PRF output alone.
    #[error("weak local_device_secret: {0}")]
    WeakDeviceSecret(&'static str),

    /// A referenced team does not exist on disk (`vault/teams/<team>/`).
    #[error("team not found: {0}")]
    TeamNotFound(String),

    /// A referenced team member is not part of the team's roster.
    #[error("team member not found: {0}")]
    MemberNotFound(String),

    /// A member id already exists in the team's roster (duplicate add).
    #[error("team member already exists: {0}")]
    MemberExists(String),

    /// A team operation would leave the team with no members (e.g. removing the
    /// last member), which is refused.
    #[error("refusing to remove the last remaining team member")]
    LastMember,

    /// A shared object referenced a Team-Key epoch the team can no longer
    /// decrypt (older than its `min_decryption_epoch`, i.e. archived).
    #[error("shared object epoch {0} is older than the team's minimum decryption epoch")]
    EpochArchived(u64),

    /// A shared-credential update arrived without any refresher provenance
    /// signature (M7). A member MUST refuse to trust/use an unsigned shared
    /// version — the authoritative guarantee is the client-verified Ed25519
    /// signature, not a server ACL.
    #[error("shared object {0} carries no refresher provenance signature")]
    MissingProvenance(String),

    /// A shared-credential update's provenance signature did not verify against
    /// the team's *authorized refresher* public key (M7): the signature is
    /// missing-valid, tampered, signed by a non-authorized member, or covers a
    /// different `(secret-id, version, ciphertext, timestamp)` tuple than the
    /// object presents. The member rejects the version cryptographically.
    #[error("shared object {0} provenance signature is invalid or from a non-authorized signer")]
    ProvenanceVerification(String),

    /// A shared secret has no authorized refresher designated for the team
    /// (neither a per-secret override nor a team default), so no published key
    /// exists to verify a refresh against.
    #[error("no authorized refresher is designated for shared secret {0}")]
    NoRefresher(String),

    /// A vault object's labels contradict what its reader expects
    /// (`specs/Platform-Login-and-Credential-Sync.md` § "Object binding",
    /// "Opening"): its `id` field names another object than the one asked
    /// for, the version is 0 for an object a relay serves, or its payload's
    /// tombstone field disagrees with the flag it is sealed under. The object
    /// is refused, never installed.
    #[error("vault object binding refused: {0}")]
    ObjectBinding(String),

    /// A **format downgrade**: a format-1 object (which binds no label) met on a
    /// vault this device migrated to format 2, or treats as migrated because its
    /// format marker is missing or invalid. It is refused unopened: not
    /// installed, overwritten, re-sealed or pushed, and its floor is not raised.
    /// Only an explicit adoption takes one over.
    #[error(
        "vault object {0} is in format 1, which this device refuses on a vault migrated to \
         format 2 (a format downgrade)"
    )]
    FormatDowngrade(String),

    /// A format-2 object of a vault this device has not migrated opened under
    /// its labels: a device of the vault ran the migration step. This device
    /// installs and pushes nothing more for the vault until its user runs the
    /// step on it (`specs/Platform-Login-and-Credential-Sync.md` § "Object
    /// binding", "A vault in both formats").
    #[error(
        "vault object {0} is in format 2: another device migrated this vault, so run the \
         migration step on this device before it syncs the vault again"
    )]
    FormatMigrationRequired(String),

    /// A format-2 object bound at a version below the one the sync ledger
    /// acknowledged for it: an older copy, refused.
    #[error(
        "vault object {object_id} is bound at version {version}, below version {acknowledged} \
         that the ledger acknowledged: an older copy, refused"
    )]
    StaleObject {
        /// The object id.
        object_id: String,
        /// The version the copy is bound at.
        version: u64,
        /// The version the ledger acknowledged for the object.
        acknowledged: u64,
    },
}

impl VaultError {
    /// Construct an [`VaultError::Io`] tagged with the offending path.
    pub(crate) fn io(path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        VaultError::Io {
            path: path.into(),
            source,
        }
    }
}
