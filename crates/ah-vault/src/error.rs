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

    /// A device roster that came from outside this host (an enrollment
    /// grant's, carried by the relay) does not prove that the vault made it:
    /// an entry whose inviter signature does not verify against the vault
    /// identity, a roster not signed as a whole by it or changed after it was
    /// signed, or one that is not well formed. Nothing of it is written
    /// (`specs/Credential-Threat-Model.md` control 12). The string is a
    /// non-secret reason naming the entry.
    #[error("device roster refused: {0}")]
    RosterRefused(String),

    /// A device roster from outside this host is older than the signed
    /// roster of the same vault this host holds (a rollback, or a stale
    /// approver's view, which may still list a device revoked since).
    #[error(
        "device roster refused: version {offered} is older than version {held} that this host holds"
    )]
    RosterRollback {
        /// The roster version this host holds.
        held: u64,
        /// The version of the roster that was offered.
        offered: u64,
    },

    /// This host's roster lists devices whose inviter signature does not
    /// verify against the vault identity (planted by a relay before joins
    /// checked every entry, or a first device of another host enrolled
    /// before rosters were signed). An approval would ship them, and the
    /// identity keys wrapped under a UMK one of them may hold, through the
    /// relay, so it is refused until
    /// [`Vault::repair_device_roster`](crate::vault::Vault::repair_device_roster)
    /// signs the ones the operator vouches for and drops the rest.
    #[error("the device roster lists unverified device(s) {0:?}; repair the roster first")]
    UnverifiedDevices(Vec<String>),

    /// This host has seen a verified roster of its vault at a later UMK epoch
    /// than the one it holds: another device revoked a device and rotated the
    /// UMK. Sealing under the old UMK is refused until this host adopts the
    /// new one ([`Vault::adopt_device_roster`](crate::vault::Vault::adopt_device_roster)):
    /// the revoked device could read such a write, and the devices that moved
    /// on could not.
    #[error(
        "refusing to seal under UMK epoch {held}: this host has seen the vault's roster at epoch {seen}; adopt it first"
    )]
    StaleUmkEpoch {
        /// The UMK epoch of the roster this host holds.
        held: u64,
        /// The later UMK epoch of the roster it has seen.
        seen: u64,
    },

    /// The vault's verified roster at a later UMK epoch does not list this
    /// device (it was revoked), so it holds no wrapping of the new UMK.
    #[error("this device is not in the vault's current device roster: it was revoked")]
    DeviceRevoked,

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
