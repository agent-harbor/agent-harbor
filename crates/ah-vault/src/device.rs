// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Device enrollment, per-device UMK wrapping, and UMK rotation (milestone M3,
//! client side).
//!
//! A **device** is a single machine that participates in the user's vault. Each
//! device owns its own X25519 + Ed25519 keypair (independent of the user
//! *identity* keypairs in [`crate::umk`]); the X25519 key is the recipient the
//! UMK is wrapped to, and the Ed25519 key lets an inviter sign the device's
//! public key (provenance, M3 deliverable) and lets the device sign its own
//! enrollment request.
//!
//! ## Key flow (design §"Device Enrollment and Trust")
//!
//! - **First device** ([`Vault::create_first_device`](crate::vault::Vault::create_first_device)):
//!   the device generates its keypair, the vault generates the UMK + identity
//!   keys (reusing [`crate::umk::WrappedVault::create`]), and the UMK is wrapped
//!   *both* under the passphrase path (M1) *and* to the device's own X25519
//!   public key. Only ciphertext + public keys are "uploaded" (see
//!   [`EnrollmentUpload`]); no plaintext key bytes ever appear in the payload.
//! - **Additional device** ([`new_enrollment_request`]): the new device
//!   generates its keypair locally and produces an [`EnrollmentRequest`]
//!   carrying only its public keys + a self-signature + a human-comparable
//!   [`Fingerprint`]. An already-trusted device (holding the unlocked UMK)
//!   verifies the fingerprint out-of-band, signs the new device key, and wraps
//!   the UMK to it ([`Vault::approve_enrollment`](crate::vault::Vault::approve_enrollment)).
//!   A fingerprint mismatch [aborts](crate::error::VaultError::FingerprintMismatch).
//! - **Revocation + rotation** ([`Vault::revoke_device`](crate::vault::Vault::revoke_device)):
//!   the revoked device's wrapped-UMK entry is dropped *and* the UMK is rotated
//!   — a fresh UMK is generated, every per-secret DEK ([`crate::object`]) is
//!   re-wrapped from the old UMK to the new one, the identity private keys are
//!   re-wrapped under the new UMK, and the new UMK is re-wrapped to the
//!   remaining devices whose inviter signature verifies (and the passphrase
//!   path) only. The revoked device's old wrapped UMK no longer opens the
//!   rotated vault.
//!
//! ## Roster trust
//!
//! The roster ([`DeviceRoster`]) reaches a joining device through a relay
//! that holds no key, so it carries its own proof: every entry is signed by
//! the vault identity (the first device signs its own at creation), the
//! roster is signed as a whole by the device that changed it, and its
//! version only grows. A joining device verifies all of it, not only its own
//! entry ([`DeviceRoster::verify`]); revocation wraps the new UMK only to
//! entries that verify; and
//! [`Vault::repair_device_roster`](crate::vault::Vault::repair_device_roster)
//! cleans a roster poisoned before these checks existed.
//!
//! ## Unlock-at-rest abstraction
//!
//! The device keypair is sealed at rest by an [`UnlockBackend`]. M3 shipped the
//! [`PassphraseBackend`] (reusing M1's Argon2id Two-Secret Key Derivation). M5
//! extends the backend set with the OS keystore, TPM 2.0 sealing, and the
//! WebAuthn passkey-PRF paths (see [`crate::unlock`]); each is just an
//! alternative way to produce the Root Unlock Key that wraps the UMK / seals the
//! device keypair at rest.

use crate::error::{Result, VaultError};
use crate::umk::WrappedVault;
use ah_vault_crypto::SymmetricKey;
use ah_vault_crypto::envelope::{unwrap_dek, wrap_dek};
use ah_vault_crypto::kdf::{Argon2Params, derive_root_unlock_key};
use ah_vault_crypto::sign::{ProvenanceSigner, ProvenanceVerifier};
use ah_vault_crypto::wrap::RecipientKeypair;
use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zeroize::{Zeroize, Zeroizing};

/// Current on-disk format version for [`DeviceRoster`] and [`ThisDevice`].
const DEVICE_FORMAT_VERSION: u8 = 1;

/// Domain-separation prefix for the device fingerprint hash. Bound into the
/// SHA-256 input so a device fingerprint can never collide with a hash computed
/// for some other purpose over the same public-key bytes.
const FINGERPRINT_DOMAIN: &[u8] = b"AH/vault/device-fingerprint/v1";

// =============================================================================
// Fingerprint / verification phrase
// =============================================================================

/// A device **fingerprint**: a SHA-256 digest over the device's X25519 +
/// Ed25519 public keys (domain-separated), rendered both as colon-grouped hex
/// and as a short human-readable verification phrase for out-of-band comparison
/// on the approving device (design §"Device Enrollment and Trust").
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fingerprint {
    /// The full 32-byte SHA-256 digest (lowercase hex).
    pub digest_hex: String,
    /// A compact display form: the first 8 bytes as `XXXX:XXXX:XXXX:XXXX`.
    pub short: String,
    /// A word-based verification phrase derived from the first bytes of the
    /// digest, easy to read aloud over a phone/video call.
    pub phrase: String,
}

impl Fingerprint {
    /// Derive the fingerprint from the device's public keys.
    pub fn from_public_keys(x25519_public: &[u8; 32], ed25519_public: &[u8; 32]) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(FINGERPRINT_DOMAIN);
        hasher.update(x25519_public);
        hasher.update(ed25519_public);
        let digest: [u8; 32] = hasher.finalize().into();

        let digest_hex = crate::hex::encode(&digest);
        let short = format!(
            "{:02X}{:02X}:{:02X}{:02X}:{:02X}{:02X}:{:02X}{:02X}",
            digest[0], digest[1], digest[2], digest[3], digest[4], digest[5], digest[6], digest[7],
        );
        let phrase = verification_phrase(&digest);
        Self {
            digest_hex,
            short,
            phrase,
        }
    }

    /// Constant-time-ish equality on the full digest (the authoritative
    /// comparison; the short/phrase forms are display aids only).
    pub fn matches(&self, other: &Fingerprint) -> bool {
        self.digest_hex == other.digest_hex
    }
}

/// A tiny PGP-wordlist-style vocabulary. Six words drawn from the digest give
/// ~`6 * log2(64)` = 36 bits of out-of-band-comparable entropy, plenty for a
/// human to spot a substituted key. (The authoritative check is the full
/// digest; this is the read-aloud aid.)
const WORDLIST: [&str; 64] = [
    "acid", "alpha", "amber", "anvil", "arc", "aspen", "atlas", "aurora", "basil", "beacon",
    "birch", "blaze", "bramble", "cedar", "cipher", "cobalt", "comet", "coral", "cosmos", "delta",
    "ember", "fable", "falcon", "fern", "flint", "garnet", "glacier", "granite", "harbor", "hazel",
    "indigo", "ivory", "jade", "jasper", "juniper", "kelp", "lagoon", "lichen", "lotus", "maple",
    "marble", "meadow", "nimbus", "north", "ocean", "onyx", "opal", "orbit", "pebble", "quartz",
    "raven", "river", "saffron", "slate", "spruce", "summit", "tundra", "umber", "vector",
    "willow", "xenon", "yarrow", "zephyr", "zinc",
];

fn verification_phrase(digest: &[u8; 32]) -> String {
    digest[..6]
        .iter()
        .map(|b| WORDLIST[(*b & 0x3f) as usize])
        .collect::<Vec<_>>()
        .join(" ")
}

// =============================================================================
// Unlock-at-rest backend
// =============================================================================

/// The Root Unlock Key produced by an [`UnlockBackend`]. It wraps the UMK and
/// (in M3) the device keypair at rest. Re-deriving it lets UMK rotation re-wrap
/// the new UMK under the unchanged passphrase path without re-prompting.
pub type RootUnlockKey = SymmetricKey;

/// A backend that produces the Root Unlock Key sealing the device's material at
/// rest (design §"Unlock Paths" / §"Decryption Configuration").
///
/// M3 shipped only [`UnlockBackend::Passphrase`]. M5 adds the additional
/// backends. Each variant is an alternative way to produce the same kind of RUK;
/// the richer backend types and the co-enrolled on-disk configuration live in
/// [`crate::unlock`] (this enum is the small dispatch over a *live* backend).
pub enum UnlockBackend {
    /// Argon2id Two-Secret Key Derivation (passphrase + client Secret Key),
    /// reusing the M1 path. This is the always-available baseline.
    Passphrase(PassphraseBackend),
    /// OS keystore (macOS Keychain / Windows Credential Manager / Linux Secret
    /// Service or kernel keyring). The RUK is read from the OS-gated keystore
    /// ([`crate::unlock::OsKeychainBackend`]); no passphrase prompt.
    OsKeychain(crate::unlock::OsKeychainBackend),
    /// TPM 2.0 sealing (feature `tpm`). The RUK is unsealed from this host's TPM
    /// ([`crate::unlock::tpm`]). Without the `tpm` feature the variant carries the
    /// sealed blob but [`root_unlock_key`](Self::root_unlock_key) returns
    /// [`VaultError::BackendUnavailable`].
    Tpm(crate::unlock::TpmBackend),
}

impl UnlockBackend {
    /// Derive the Root Unlock Key from this backend. Backends that depend on
    /// host hardware/state return a typed error (they never panic) so callers
    /// can fall back to another co-enrolled path.
    pub fn root_unlock_key(&self) -> Result<RootUnlockKey> {
        match self {
            UnlockBackend::Passphrase(p) => p.root_unlock_key(),
            UnlockBackend::OsKeychain(k) => k.root_unlock_key(),
            UnlockBackend::Tpm(t) => t.root_unlock_key(),
        }
    }
}

/// The passphrase ("password") unlock backend: Argon2id 2SKD over the
/// passphrase + the vault's client Secret Key, producing the Root Unlock Key.
/// This reuses the exact M1 derivation ([`derive_root_unlock_key`]).
pub struct PassphraseBackend {
    passphrase: String,
    secret_key: Vec<u8>,
    kdf: Argon2Params,
}

impl PassphraseBackend {
    /// Build the backend from the live passphrase and the vault's stored 2SKD
    /// parameters (Secret Key + Argon2id cost/salt), as read from `umk.json`.
    pub fn new(passphrase: &str, secret_key: &[u8], kdf: Argon2Params) -> Self {
        Self {
            passphrase: passphrase.to_string(),
            secret_key: secret_key.to_vec(),
            kdf,
        }
    }

    /// Convenience: build the backend from a [`WrappedVault`] and a passphrase.
    pub fn from_wrapped(wrapped: &WrappedVault, passphrase: &str) -> Self {
        Self::new(passphrase, &wrapped.secret_key, wrapped.kdf.clone())
    }

    /// Derive the Root Unlock Key from the passphrase + Secret Key (Argon2id
    /// 2SKD). Used to unwrap/wrap the UMK and seal the device keypair at rest.
    pub fn root_unlock_key(&self) -> Result<RootUnlockKey> {
        Ok(derive_root_unlock_key(
            self.passphrase.as_bytes(),
            &self.secret_key,
            &self.kdf,
        )?)
    }
}

impl Drop for PassphraseBackend {
    fn drop(&mut self) {
        self.passphrase.zeroize();
        self.secret_key.zeroize();
    }
}

// =============================================================================
// Device records + roster (on-disk)
// =============================================================================

/// One enrolled device's public record, stored in the [`DeviceRoster`]
/// (`vault/devices.json`). Holds **only** public keys, non-secret metadata, and
/// the UMK wrapped to this device's X25519 public key (opaque ciphertext).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DeviceRecord {
    /// Stable device id (a random 128-bit hex token chosen at enrollment).
    pub id: String,
    /// Human-readable device name (renameable; non-authoritative).
    pub name: String,
    /// The device's X25519 public key (the UMK is wrapped to this).
    #[serde(with = "crate::hex::array32")]
    pub x25519_public: [u8; 32],
    /// The device's Ed25519 public key (signs its own enrollment request).
    #[serde(with = "crate::hex::array32")]
    pub ed25519_public: [u8; 32],
    /// The UMK wrapped (sealed-box style) to this device's X25519 public key.
    /// Opaque ciphertext; only this device's private key can unwrap it.
    #[serde(with = "crate::hex::vec")]
    pub wrapped_umk: Vec<u8>,
    /// The vault identity's Ed25519 signature over this device's public keys
    /// ([`sign_device_invite`]), proving a holder of the identity key
    /// authorized the device (provenance; design §"Device Enrollment and
    /// Trust"). Every entry carries one: an approving device signs the keys
    /// it approves, and the first device signs its own at vault creation
    /// ([`Self::self_enrolled`]). A first device enrolled before rosters were
    /// signed has none until
    /// [`Vault::repair_device_roster`](crate::vault::Vault::repair_device_roster)
    /// (or the next approval or revocation on that device) signs it; an entry
    /// whose signature does not verify never receives the UMK.
    #[serde(with = "crate::hex::vec", default)]
    pub inviter_signature: Vec<u8>,
    /// Whether this is the device that created the vault: the identity
    /// signed its keys at creation rather than on an approval. Such an entry
    /// is not an *invited* device ([`DeviceRoster::invited_device_keys`]).
    /// Covered by the roster signature like every other field.
    #[serde(default, skip_serializing_if = "core::ops::Not::not")]
    pub self_enrolled: bool,
}

impl DeviceRecord {
    /// The fingerprint of this device's published public keys.
    pub fn fingerprint(&self) -> Fingerprint {
        Fingerprint::from_public_keys(&self.x25519_public, &self.ed25519_public)
    }

    /// Verify this entry's inviter signature against the vault identity's
    /// Ed25519 public key: whether a holder of the identity key vouched for
    /// these device keys. An empty signature does not verify.
    pub fn verify_inviter(&self, identity_ed25519_public: &[u8; 32]) -> Result<()> {
        verify_device_invite(
            identity_ed25519_public,
            &self.x25519_public,
            &self.ed25519_public,
            &self.inviter_signature,
        )
    }
}

/// Label of the whole-roster signature
/// ([`ProvenanceSigner::sign_context`]), which keeps it apart from every other
/// signature the identity key makes.
const ROSTER_SIGN_LABEL: &[u8] = b"AH/vault/device-roster/v1";

/// The on-disk device roster (`vault/devices.json`): the full set of enrolled
/// devices for this vault. Server-readable metadata + opaque wrapped-UMK
/// ciphertext; never any plaintext key.
///
/// ## Signed and versioned
///
/// A roster leaves the host only in an [`EnrollmentGrant`], through a relay
/// that holds no key, so it proves itself
/// (`specs/Credential-Threat-Model.md` control 12):
///
/// - every entry carries the vault identity's signature over its keys
///   ([`DeviceRecord::inviter_signature`]), so a relay cannot add a device;
/// - the roster as a whole (every field of every entry, the epoch and the
///   version) is signed by the device that made the change, with the vault
///   identity key it holds ([`Self::signature`]), so a relay cannot drop,
///   duplicate, rename or re-point an entry either;
/// - [`Self::roster_version`] grows by one with every change, so a host that
///   holds a signed roster refuses an older one ([`VaultError::RosterRollback`]).
///
/// A roster from outside is checked with [`Self::verify`] before anything of
/// it is used. The host's own `devices.json` is trusted like the rest of the
/// vault directory, but an entry of it whose signature does not verify (left
/// by a join made before joins checked every entry) never receives a UMK.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DeviceRoster {
    /// On-disk format version.
    pub version: u8,
    /// Current UMK epoch (incremented on every rotation). Starts at 1.
    pub umk_epoch: u64,
    /// Enrolled devices, keyed by device id.
    pub devices: Vec<DeviceRecord>,
    /// Monotonic version of this roster: every change a device of the vault
    /// makes (creation, approval, revocation, repair, a rename made while
    /// unlocked) increases it by one before the roster is signed. `0` for a
    /// roster written before rosters were signed.
    #[serde(default)]
    pub roster_version: u64,
    /// The id of the device that made and signed this version (empty when
    /// the signing host is not a device of the vault). Covered by
    /// [`Self::signature`]; it records who changed the roster, it does not
    /// change what verifies it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub signed_by: String,
    /// The vault identity's Ed25519 signature over the whole roster (see
    /// [`Self::verify_signature`]). Empty for a roster written before rosters
    /// were signed; stale after a rename made while the vault was locked,
    /// until the next signed change (every path that sends a roster off the
    /// host signs it first).
    #[serde(
        with = "crate::hex::vec",
        default,
        skip_serializing_if = "Vec::is_empty"
    )]
    pub signature: Vec<u8>,
}

impl Default for DeviceRoster {
    fn default() -> Self {
        Self {
            version: DEVICE_FORMAT_VERSION,
            umk_epoch: 1,
            devices: Vec::new(),
            roster_version: 0,
            signed_by: String::new(),
            signature: Vec::new(),
        }
    }
}

/// Append `bytes` with its length as a big-endian `u64` in front, so that no
/// two different field sequences encode to the same bytes.
fn push_field(message: &mut Vec<u8>, bytes: &[u8]) {
    message.extend_from_slice(&(bytes.len() as u64).to_be_bytes());
    message.extend_from_slice(bytes);
}

impl DeviceRoster {
    /// Look up a device record by id.
    pub fn get(&self, id: &str) -> Option<&DeviceRecord> {
        self.devices.iter().find(|d| d.id == id)
    }

    /// Mutable lookup by id.
    pub fn get_mut(&mut self, id: &str) -> Option<&mut DeviceRecord> {
        self.devices.iter_mut().find(|d| d.id == id)
    }

    /// Whether a device with this id is enrolled.
    pub fn contains(&self, id: &str) -> bool {
        self.devices.iter().any(|d| d.id == id)
    }

    /// The devices of this roster that the vault identity invited, with the
    /// identity's signature over their keys ([`DeviceRecord::inviter_signature`]):
    /// every device but a self-enrolled first device (which signs its own
    /// keys at creation, [`DeviceRecord::self_enrolled`], or carries no
    /// signature when it was enrolled before rosters were signed). See
    /// [`InvitedDeviceKeys`].
    pub fn invited_device_keys(&self) -> Vec<InvitedDeviceKeys> {
        self.devices
            .iter()
            .filter(|device| !device.self_enrolled && !device.inviter_signature.is_empty())
            .map(|device| InvitedDeviceKeys {
                x25519_public: device.x25519_public,
                ed25519_public: device.ed25519_public,
                inviter_signature: device.inviter_signature.clone(),
            })
            .collect()
    }

    /// The exact bytes [`Self::signature`] covers: a fixed layout of the
    /// vault identity's public keys (so a roster cannot be moved to another
    /// vault), the format version, [`Self::roster_version`],
    /// [`Self::umk_epoch`], [`Self::signed_by`] and every field of every entry
    /// in order, each variable-length field prefixed by its length. Not JSON:
    /// the bytes must not depend on a serializer's choices.
    fn signed_context(
        &self,
        identity_x25519_public: &[u8; 32],
        identity_ed25519_public: &[u8; 32],
    ) -> Vec<u8> {
        let mut message = Vec::new();
        message.extend_from_slice(identity_x25519_public);
        message.extend_from_slice(identity_ed25519_public);
        message.push(self.version);
        message.extend_from_slice(&self.roster_version.to_be_bytes());
        message.extend_from_slice(&self.umk_epoch.to_be_bytes());
        push_field(&mut message, self.signed_by.as_bytes());
        message.extend_from_slice(&(self.devices.len() as u64).to_be_bytes());
        for device in &self.devices {
            push_field(&mut message, device.id.as_bytes());
            push_field(&mut message, device.name.as_bytes());
            message.extend_from_slice(&device.x25519_public);
            message.extend_from_slice(&device.ed25519_public);
            push_field(&mut message, &device.wrapped_umk);
            push_field(&mut message, &device.inviter_signature);
            message.push(u8::from(device.self_enrolled));
        }
        message
    }

    /// Record a change: increase [`Self::roster_version`] by one, name
    /// `signed_by` as the device that made it, and sign the whole roster with
    /// the vault identity key `identity` (whose X25519 half is
    /// `identity_x25519_public`). Every change a device makes goes through
    /// here, which is what keeps the version monotonic.
    ///
    /// The vault never signs a roster an entry of which it did not sign: a
    /// roster that lists one fails with [`VaultError::UnverifiedDevices`] and
    /// is left as it was, so a whole-roster signature always vouches for
    /// every entry under it.
    pub(crate) fn advance_and_sign(
        &mut self,
        identity: &ProvenanceSigner,
        identity_x25519_public: &[u8; 32],
        signed_by: &str,
    ) -> Result<()> {
        let identity_ed25519_public = identity.verifying_key().to_bytes();
        let unverified = self.unverified_device_ids(&identity_ed25519_public);
        if !unverified.is_empty() {
            return Err(VaultError::UnverifiedDevices(unverified));
        }
        self.roster_version = self
            .roster_version
            .checked_add(1)
            .ok_or(VaultError::Malformed("device roster version overflow"))?;
        self.signed_by = signed_by.to_string();
        let context = self.signed_context(identity_x25519_public, &identity_ed25519_public);
        self.signature = identity.sign_context(ROSTER_SIGN_LABEL, &context).to_vec();
        Ok(())
    }

    /// Verify the whole-roster signature ([`Self::signature`]) against the
    /// vault identity: the roster is exactly as a holder of the identity key
    /// signed it. Says nothing about the entries' own signatures
    /// ([`Self::verify`] checks both).
    pub fn verify_signature(
        &self,
        identity_x25519_public: &[u8; 32],
        identity_ed25519_public: &[u8; 32],
    ) -> Result<()> {
        if self.signature.is_empty() {
            return Err(VaultError::RosterRefused(
                "the roster is not signed by the vault".to_string(),
            ));
        }
        let signature: [u8; 64] = self.signature.as_slice().try_into().map_err(|_| {
            VaultError::RosterRefused("the roster signature has the wrong length".to_string())
        })?;
        let verifier = ProvenanceVerifier::from_bytes(*identity_ed25519_public)?;
        verifier
            .verify_context(
                ROSTER_SIGN_LABEL,
                &self.signed_context(identity_x25519_public, identity_ed25519_public),
                &signature,
            )
            .map_err(|_| {
                VaultError::RosterRefused(
                    "the roster signature does not verify against the vault identity \
                     (the roster was changed after it was signed, or another vault signed it)"
                        .to_string(),
                )
            })
    }

    /// Everything a roster from outside this host must prove before any of
    /// it is used ([`VaultError::RosterRefused`] otherwise): it is in this
    /// format, no device id is listed twice, **every** entry's inviter
    /// signature verifies against the vault identity, and the roster as a
    /// whole carries a valid signature of that identity. Error texts name an
    /// entry by its id (escaped, since a relay chose it) and the fingerprint
    /// of its keys, never by its free-text name.
    pub fn verify(
        &self,
        identity_x25519_public: &[u8; 32],
        identity_ed25519_public: &[u8; 32],
    ) -> Result<()> {
        if self.version != DEVICE_FORMAT_VERSION {
            return Err(VaultError::RosterRefused(format!(
                "unsupported roster format version {}",
                self.version
            )));
        }
        let mut ids = std::collections::BTreeSet::new();
        for device in &self.devices {
            if !ids.insert(device.id.as_str()) {
                return Err(VaultError::RosterRefused(format!(
                    "device id {:?} is listed twice",
                    device.id
                )));
            }
        }
        for device in &self.devices {
            if device.verify_inviter(identity_ed25519_public).is_err() {
                return Err(VaultError::RosterRefused(format!(
                    "device {:?} (fingerprint {}) carries no inviter signature of the vault \
                     identity that verifies",
                    device.id,
                    device.fingerprint().short
                )));
            }
        }
        self.verify_signature(identity_x25519_public, identity_ed25519_public)
    }

    /// Whether `other` lists exactly what this roster does (every field the
    /// roster signature covers), for the vault with these identity keys.
    pub(crate) fn same_contents(
        &self,
        other: &DeviceRoster,
        identity_x25519_public: &[u8; 32],
        identity_ed25519_public: &[u8; 32],
    ) -> bool {
        self.signed_context(identity_x25519_public, identity_ed25519_public)
            == other.signed_context(identity_x25519_public, identity_ed25519_public)
    }

    /// The ids of the entries whose inviter signature does not verify
    /// against the vault identity.
    pub fn unverified_device_ids(&self, identity_ed25519_public: &[u8; 32]) -> Vec<String> {
        self.devices
            .iter()
            .filter(|device| device.verify_inviter(identity_ed25519_public).is_err())
            .map(|device| device.id.clone())
            .collect()
    }

    /// Sign this host's own entry (`own`, from `this-device.json`: the id
    /// **and** both public keys must match) with the vault identity when its
    /// signature does not verify. Such an entry is a first device enrolled
    /// before rosters were signed: it holds the identity key, and the keys
    /// are its own, so no one else's word is needed. An entry with no
    /// signature at all is marked [`DeviceRecord::self_enrolled`]. Returns
    /// whether the entry was signed.
    pub(crate) fn sign_own_entry(
        &mut self,
        identity: &ProvenanceSigner,
        own: Option<&ThisDevice>,
    ) -> bool {
        let Some(own) = own else {
            return false;
        };
        let identity_ed25519_public = identity.verifying_key().to_bytes();
        let Some(entry) = self.devices.iter_mut().find(|device| {
            device.id == own.id
                && device.x25519_public == own.x25519_public
                && device.ed25519_public == own.ed25519_public
        }) else {
            return false;
        };
        if entry.verify_inviter(&identity_ed25519_public).is_ok() {
            return false;
        }
        if entry.inviter_signature.is_empty() {
            entry.self_enrolled = true;
        }
        entry.inviter_signature =
            sign_device_invite(identity, &entry.x25519_public, &entry.ed25519_public).to_vec();
        true
    }

    /// Drop every entry whose inviter signature does not verify against the
    /// vault identity, returning what was dropped. A dropped entry may hold
    /// the current UMK (a revocation made before revocations checked
    /// signatures wrapped it to every entry), so every caller rotates the
    /// UMK after dropping one.
    pub(crate) fn retain_verified(
        &mut self,
        identity_ed25519_public: &[u8; 32],
    ) -> Vec<DroppedDevice> {
        let mut dropped = Vec::new();
        self.devices.retain(|device| {
            let verified = device.verify_inviter(identity_ed25519_public).is_ok();
            if !verified {
                dropped.push(DroppedDevice::of(device));
            }
            verified
        });
        dropped
    }

    /// Which devices of this roster hold its UMK epoch, given the
    /// acknowledgements collected from them ([`RosterAck`]): the device that
    /// signed the roster does, and so does every device whose
    /// acknowledgement of this epoch (or a later one) is its own signature.
    /// An acknowledgement that does not verify, or names a device that is not
    /// in the roster, counts for nothing.
    pub fn rotation_status(
        &self,
        identity_ed25519_public: &[u8; 32],
        acks: &[RosterAck],
    ) -> RotationStatus {
        let (acknowledged, pending) = self
            .devices
            .iter()
            .map(|device| device.id.clone())
            .partition::<Vec<_>, _>(|id| {
                *id == self.signed_by
                    || acks.iter().any(|ack| {
                        ack.device_id == *id
                            && ack.umk_epoch >= self.umk_epoch
                            && self.get(id).is_some_and(|entry| {
                                ack.verifies_for(entry, identity_ed25519_public)
                            })
                    })
            });
        RotationStatus {
            umk_epoch: self.umk_epoch,
            acknowledged,
            pending,
        }
    }

    /// What a check of this roster finds, entry by entry, without changing
    /// anything: whether each entry's signature verifies against the vault
    /// identity (`own` is this host's device, whose unsigned entry is the
    /// next signed change's to sign), and whether the roster as a whole is
    /// signed. See [`RosterAudit`].
    pub fn audit(
        &self,
        identity_x25519_public: &[u8; 32],
        identity_ed25519_public: &[u8; 32],
        own: Option<&ThisDevice>,
    ) -> RosterAudit {
        let entries = self
            .devices
            .iter()
            .map(|device| {
                let status = if device.verify_inviter(identity_ed25519_public).is_ok() {
                    EntryStatus::Verified
                } else if own.is_some_and(|own| {
                    own.id == device.id
                        && own.x25519_public == device.x25519_public
                        && own.ed25519_public == device.ed25519_public
                }) {
                    EntryStatus::OwnEntryUnsigned
                } else {
                    EntryStatus::Unverified
                };
                RosterEntryAudit {
                    id: device.id.clone(),
                    name: device.name.clone(),
                    fingerprint: device.fingerprint(),
                    status,
                }
            })
            .collect();
        let signature = if self.signature.is_empty() {
            RosterSignatureStatus::Missing
        } else if self.verify_signature(identity_x25519_public, identity_ed25519_public).is_ok() {
            RosterSignatureStatus::Valid
        } else {
            RosterSignatureStatus::DoesNotVerify
        };
        RosterAudit {
            roster_version: self.roster_version,
            umk_epoch: self.umk_epoch,
            signed_by: self.signed_by.clone(),
            signature,
            entries,
        }
    }
}

/// A roster entry a revocation or a repair dropped because its inviter
/// signature did not verify (see [`DeviceRoster::retain_verified`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DroppedDevice {
    /// The entry's device id, as the roster listed it.
    pub id: String,
    /// The entry's name, as the roster listed it (free text a relay may have
    /// chosen: escape it before printing).
    pub name: String,
    /// The fingerprint of the entry's keys.
    pub fingerprint: Fingerprint,
}

impl DroppedDevice {
    fn of(device: &DeviceRecord) -> Self {
        Self {
            id: device.id.clone(),
            name: device.name.clone(),
            fingerprint: device.fingerprint(),
        }
    }
}

/// How one roster entry fares against the vault identity ([`RosterAudit`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryStatus {
    /// The vault identity signed this device's keys.
    Verified,
    /// This host's own entry, without a signature that verifies: a first
    /// device enrolled before rosters were signed. The next approval,
    /// revocation or repair on this host signs it.
    OwnEntryUnsigned,
    /// Nothing proves the vault invited this device: planted by a relay
    /// before joins checked every entry, or the unsigned first device of
    /// another host. It never receives a UMK; a revocation or a repair
    /// drops it (a repair keeps it if the operator vouches for its
    /// fingerprint).
    Unverified,
}

/// Whether a roster carries a whole-roster signature of the vault identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RosterSignatureStatus {
    /// Signed, and the signature verifies.
    Valid,
    /// Written before rosters were signed.
    Missing,
    /// Signed, but changed since: a rename made while the vault was locked
    /// (the next signed change signs it again), or an edit of the file.
    DoesNotVerify,
}

/// One entry of a [`RosterAudit`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RosterEntryAudit {
    /// The device id.
    pub id: String,
    /// The device name (free text: escape it before printing).
    pub name: String,
    /// The fingerprint of the device's keys, to compare with the real device.
    pub fingerprint: Fingerprint,
    /// Whether the vault identity vouched for it.
    pub status: EntryStatus,
}

/// What [`Vault::audit_device_roster`](crate::vault::Vault::audit_device_roster)
/// finds: the roster's version and epoch, its whole-roster signature, and
/// every entry's standing. It changes nothing and needs no unlock (only
/// public keys are involved), so `device list` can show it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RosterAudit {
    /// [`DeviceRoster::roster_version`].
    pub roster_version: u64,
    /// [`DeviceRoster::umk_epoch`].
    pub umk_epoch: u64,
    /// [`DeviceRoster::signed_by`].
    pub signed_by: String,
    /// The whole-roster signature.
    pub signature: RosterSignatureStatus,
    /// Every entry, in roster order.
    pub entries: Vec<RosterEntryAudit>,
}

impl RosterAudit {
    /// The entries nothing proves the vault invited.
    pub fn unverified(&self) -> impl Iterator<Item = &RosterEntryAudit> {
        self.entries.iter().filter(|entry| entry.status == EntryStatus::Unverified)
    }
}

/// What [`Vault::repair_device_roster`](crate::vault::Vault::repair_device_roster) did.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RosterRepair {
    /// The roster version the repair wrote.
    pub roster_version: u64,
    /// The UMK epoch after the repair.
    pub umk_epoch: u64,
    /// The entries the repair signed with the vault identity: this host's own
    /// unsigned entry, and the entries the operator vouched for.
    pub signed: Vec<String>,
    /// The entries it dropped: their signature did not verify and nobody
    /// vouched for them.
    pub dropped: Vec<DroppedDevice>,
    /// Whether the UMK was rotated: always when an entry was dropped, since
    /// it may have held the UMK.
    pub rotated: bool,
}

/// What [`Vault::revoke_device_reporting`](crate::vault::Vault::revoke_device_reporting) did.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Revocation {
    /// The revoked device id.
    pub revoked: String,
    /// The roster version the revocation wrote.
    pub roster_version: u64,
    /// The new UMK epoch.
    pub umk_epoch: u64,
    /// The devices the new UMK was wrapped to.
    pub remaining: Vec<String>,
    /// Entries dropped beside the revoked device because their inviter
    /// signature did not verify: they did not receive the new UMK.
    pub dropped_unverified: Vec<DroppedDevice>,
}

/// What [`Vault::observe_device_roster`](crate::vault::Vault::observe_device_roster)
/// found in a roster synced from another device.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "status")]
pub enum RosterObservation {
    /// The roster this host holds.
    Current,
    /// A later roster than this host holds, recorded until it is adopted.
    Newer {
        /// Its roster version.
        roster_version: u64,
        /// Its UMK epoch.
        umk_epoch: u64,
        /// It carries a later UMK epoch than this host holds: sealing is
        /// refused until it is adopted.
        umk_rotated: bool,
        /// It lists this device; `false` means this device was revoked.
        lists_this_device: bool,
    },
}

/// What [`Vault::adopt_device_roster`](crate::vault::Vault::adopt_device_roster) did.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RosterAdoption {
    /// The roster version this host now holds.
    pub roster_version: u64,
    /// The UMK epoch this host now holds.
    pub umk_epoch: u64,
    /// This host moved to another UMK (unwrapped from its own entry).
    pub umk_rotated: bool,
    /// Local objects re-wrapped from the old UMK to the new one.
    pub rewrapped_objects: usize,
}

/// Domain label of a device's acknowledgement of a roster
/// ([`RosterAck`]), signed with the device's own Ed25519 key.
const ROSTER_ACK_LABEL: &[u8] = b"AH/vault/device-roster-ack/v1";

/// A device's signed statement that it holds the vault's roster at
/// `roster_version` and the UMK of `umk_epoch`
/// ([`Vault::acknowledge_device_roster`](crate::vault::Vault::acknowledge_device_roster)).
/// The device that rotated the UMK collects these through the relay and
/// reports the rotation pending on every remaining device without one
/// ([`DeviceRoster::rotation_status`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RosterAck {
    /// The acknowledging device's id.
    pub device_id: String,
    /// The roster version it holds.
    pub roster_version: u64,
    /// The UMK epoch it holds.
    pub umk_epoch: u64,
    /// Its Ed25519 signature over the vault identity, the fields above and
    /// its own public keys.
    #[serde(with = "crate::hex::vec")]
    pub signature: Vec<u8>,
}

impl RosterAck {
    fn context(
        identity_ed25519_public: &[u8; 32],
        device: &DeviceRecord,
        roster_version: u64,
        umk_epoch: u64,
    ) -> Vec<u8> {
        let mut message = Vec::new();
        message.extend_from_slice(identity_ed25519_public);
        push_field(&mut message, device.id.as_bytes());
        message.extend_from_slice(&device.x25519_public);
        message.extend_from_slice(&device.ed25519_public);
        message.extend_from_slice(&roster_version.to_be_bytes());
        message.extend_from_slice(&umk_epoch.to_be_bytes());
        message
    }

    /// Sign an acknowledgement as `device` (whose roster entry is `entry`)
    /// of `roster`.
    pub(crate) fn sign(
        device: &ProvenanceSigner,
        entry: &DeviceRecord,
        roster: &DeviceRoster,
        identity_ed25519_public: &[u8; 32],
    ) -> Self {
        let context = Self::context(
            identity_ed25519_public,
            entry,
            roster.roster_version,
            roster.umk_epoch,
        );
        Self {
            device_id: entry.id.clone(),
            roster_version: roster.roster_version,
            umk_epoch: roster.umk_epoch,
            signature: device.sign_context(ROSTER_ACK_LABEL, &context).to_vec(),
        }
    }

    /// Whether this acknowledgement is `entry`'s own signature.
    fn verifies_for(&self, entry: &DeviceRecord, identity_ed25519_public: &[u8; 32]) -> bool {
        let Ok(signature) = <[u8; 64]>::try_from(self.signature.as_slice()) else {
            return false;
        };
        let Ok(verifier) = ProvenanceVerifier::from_bytes(entry.ed25519_public) else {
            return false;
        };
        let context = Self::context(
            identity_ed25519_public,
            entry,
            self.roster_version,
            self.umk_epoch,
        );
        verifier.verify_context(ROSTER_ACK_LABEL, &context, &signature).is_ok()
    }
}

/// Which devices of a roster hold its UMK epoch
/// ([`DeviceRoster::rotation_status`]): until `pending` is empty the
/// rotation is "pending on N devices", which go on sealing under the old UMK
/// until they adopt the roster.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RotationStatus {
    /// The roster's UMK epoch.
    pub umk_epoch: u64,
    /// Devices that hold it: the device that signed the roster, and every
    /// device with a verified acknowledgement of this epoch or a later one.
    pub acknowledged: Vec<String>,
    /// Devices of the roster without one.
    pub pending: Vec<String>,
}

/// An invited device's public keys and the vault identity's signature over
/// them, as a roster records it ([`DeviceRecord::inviter_signature`],
/// [`sign_device_invite`]).
///
/// It is evidence of **which vault** a roster belongs to that needs neither
/// `umk.json` nor the UMK. The identity's public key cannot be recovered from
/// an Ed25519 signature (the signature binds the key but does not carry it),
/// so no vault fingerprint can be derived from it; but a candidate identity
/// key, the one an [`EnrollmentGrant`] carries, can be checked against it
/// ([`identity_signed_all`]). Only a holder of that identity's private key
/// makes such a signature, and the identity keys never change (a UMK rotation
/// re-wraps them), so every invited device of one vault verifies under the
/// same key. A join of a host whose `umk.json` is gone is pinned this way
/// (`specs/Self-Hosted-Fleet.md` §3.2.2).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InvitedDeviceKeys {
    /// The device's X25519 public key.
    #[serde(with = "crate::hex::array32")]
    pub x25519_public: [u8; 32],
    /// The device's Ed25519 public key.
    #[serde(with = "crate::hex::array32")]
    pub ed25519_public: [u8; 32],
    /// The vault identity's Ed25519 signature over both.
    #[serde(with = "crate::hex::vec")]
    pub inviter_signature: Vec<u8>,
}

impl InvitedDeviceKeys {
    /// Whether the vault identity whose Ed25519 public key is
    /// `identity_ed25519_public` made this signature.
    pub fn signed_by(&self, identity_ed25519_public: &[u8; 32]) -> bool {
        verify_device_invite(
            identity_ed25519_public,
            &self.x25519_public,
            &self.ed25519_public,
            &self.inviter_signature,
        )
        .is_ok()
    }
}

/// Whether the vault identity `identity_ed25519_public` signed **every** one of
/// `invited`, and there is at least one: the check a grant passes when a join
/// is pinned by a roster rather than by a fingerprint ([`InvitedDeviceKeys`]).
/// An empty list proves nothing and is `false`; so is a list one entry of
/// which another identity signed, which no roster of one vault holds.
pub fn identity_signed_all(
    identity_ed25519_public: &[u8; 32],
    invited: &[InvitedDeviceKeys],
) -> bool {
    !invited.is_empty() && invited.iter().all(|keys| keys.signed_by(identity_ed25519_public))
}

/// This host's own device identity (`vault/this-device.json`): its id plus its
/// X25519/Ed25519 *private* keys wrapped at rest under the [`UnlockBackend`]'s
/// Root Unlock Key. The plaintext private keys never touch disk.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ThisDevice {
    /// On-disk format version.
    pub version: u8,
    /// This host's device id (matches its [`DeviceRecord`] in the roster).
    pub id: String,
    /// The device's X25519 public key (mirrored for convenience).
    #[serde(with = "crate::hex::array32")]
    pub x25519_public: [u8; 32],
    /// The device's Ed25519 public key (mirrored for convenience).
    #[serde(with = "crate::hex::array32")]
    pub ed25519_public: [u8; 32],
    /// The device X25519 private key wrapped under the Root Unlock Key.
    #[serde(with = "crate::hex::vec")]
    pub wrapped_x25519_secret: Vec<u8>,
    /// The device Ed25519 signing seed wrapped under the Root Unlock Key.
    #[serde(with = "crate::hex::vec")]
    pub wrapped_ed25519_seed: Vec<u8>,
}

impl ThisDevice {
    /// Unwrap this host's device keypair using the Root Unlock Key from an
    /// [`UnlockBackend`]. The keypair is needed to unwrap the UMK from this
    /// device's roster entry, and to sign as this device.
    pub fn unlock(&self, ruk: &RootUnlockKey) -> Result<DeviceKeypair> {
        if self.version != DEVICE_FORMAT_VERSION {
            return Err(VaultError::Malformed("unsupported this-device version"));
        }
        let x25519_secret = unwrap_dek(ruk, &self.wrapped_x25519_secret)?;
        let ed25519_seed = unwrap_dek(ruk, &self.wrapped_ed25519_seed)?;

        let x25519 = RecipientKeypair::from_secret_bytes(*x25519_secret.as_bytes());
        let ed25519 = ProvenanceSigner::from_seed(*ed25519_seed.as_bytes());

        // Sanity: the unwrapped private keys must regenerate the stored public
        // keys, otherwise the at-rest material is inconsistent/tampered.
        if x25519.public().to_bytes() != self.x25519_public
            || ed25519.verifying_key().to_bytes() != self.ed25519_public
        {
            return Err(VaultError::Malformed(
                "device public key does not match unwrapped device private key",
            ));
        }
        Ok(DeviceKeypair { x25519, ed25519 })
    }

    /// This device's record with its keypair re-wrapped from `current` to
    /// `new` (the Root Unlock Keys of the current and the new passphrase,
    /// [`crate::WrappedVault::with_new_passphrase`]). The id and the public
    /// keys are kept. A `current` that does not open the keypair, or a
    /// keypair that does not match the public keys, is an error and nothing
    /// is produced.
    pub fn with_new_root_unlock_key(
        &self,
        current: &RootUnlockKey,
        new: &RootUnlockKey,
    ) -> Result<Self> {
        // Checks the version and that the keys match their public halves.
        self.unlock(current)?;
        let x25519_secret = unwrap_dek(current, &self.wrapped_x25519_secret)?;
        let ed25519_seed = unwrap_dek(current, &self.wrapped_ed25519_seed)?;
        Ok(Self {
            version: self.version,
            id: self.id.clone(),
            x25519_public: self.x25519_public,
            ed25519_public: self.ed25519_public,
            wrapped_x25519_secret: wrap_dek(new, &x25519_secret)?,
            wrapped_ed25519_seed: wrap_dek(new, &ed25519_seed)?,
        })
    }
}

/// A live (unwrapped) device keypair: the X25519 recipient key and the Ed25519
/// signer. Private bytes zeroize on drop via the dalek-backed types.
pub struct DeviceKeypair {
    /// X25519 recipient keypair (the UMK is wrapped to its public key).
    pub x25519: RecipientKeypair,
    /// Ed25519 signing keypair (signs enrollment requests as this device).
    pub ed25519: ProvenanceSigner,
}

impl core::fmt::Debug for DeviceKeypair {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("DeviceKeypair").finish_non_exhaustive()
    }
}

/// A freshly-generated device keypair plus the material needed to persist it.
/// Produced by [`generate_device`]; consumed when building a [`ThisDevice`].
pub struct GeneratedDevice {
    /// The random device id.
    pub id: String,
    /// The live keypair.
    pub keypair: DeviceKeypair,
    /// Raw X25519 secret bytes (to be wrapped at rest); zeroized on drop via
    /// [`Zeroizing`].
    x25519_secret: Zeroizing<[u8; 32]>,
    /// Raw Ed25519 seed bytes (to be wrapped at rest); zeroized on drop.
    ed25519_seed: Zeroizing<[u8; 32]>,
}

impl GeneratedDevice {
    /// This device's X25519 public key.
    pub fn x25519_public(&self) -> [u8; 32] {
        self.keypair.x25519.public().to_bytes()
    }
    /// This device's Ed25519 public key.
    pub fn ed25519_public(&self) -> [u8; 32] {
        self.keypair.ed25519.verifying_key().to_bytes()
    }
    /// This device's fingerprint.
    pub fn fingerprint(&self) -> Fingerprint {
        Fingerprint::from_public_keys(&self.x25519_public(), &self.ed25519_public())
    }

    /// Seal this device's keypair at rest under `ruk`, returning the persistable
    /// [`ThisDevice`] and the live keypair. The raw private bytes are zeroized
    /// when `self` is dropped (the byte arrays are [`Zeroizing`]).
    pub fn seal_at_rest(self, ruk: &RootUnlockKey) -> Result<(ThisDevice, DeviceKeypair)> {
        let wrapped_x25519_secret = wrap_dek(ruk, &SymmetricKey::from_bytes(*self.x25519_secret))?;
        let wrapped_ed25519_seed = wrap_dek(ruk, &SymmetricKey::from_bytes(*self.ed25519_seed))?;

        let this = ThisDevice {
            version: DEVICE_FORMAT_VERSION,
            id: self.id.clone(),
            x25519_public: self.keypair.x25519.public().to_bytes(),
            ed25519_public: self.keypair.ed25519.verifying_key().to_bytes(),
            wrapped_x25519_secret,
            wrapped_ed25519_seed,
        };
        Ok((this, self.keypair))
    }
}

/// Generate a fresh device identity: a random id and a new X25519 + Ed25519
/// keypair. The raw private bytes are held only until [`GeneratedDevice::seal_at_rest`].
pub fn generate_device() -> GeneratedDevice {
    let mut id_bytes = [0u8; 16];
    OsRng.fill_bytes(&mut id_bytes);
    let id = crate::hex::encode(&id_bytes);

    let mut x25519_secret = [0u8; 32];
    OsRng.fill_bytes(&mut x25519_secret);
    let mut ed25519_seed = [0u8; 32];
    OsRng.fill_bytes(&mut ed25519_seed);

    let x25519 = RecipientKeypair::from_secret_bytes(x25519_secret);
    let ed25519 = ProvenanceSigner::from_seed(ed25519_seed);

    GeneratedDevice {
        id,
        keypair: DeviceKeypair { x25519, ed25519 },
        x25519_secret: Zeroizing::new(x25519_secret),
        ed25519_seed: Zeroizing::new(ed25519_seed),
    }
}

/// On-disk format version of [`PendingDeviceEnrollment`].
const PENDING_ENROLLMENT_FORMAT_VERSION: u8 = 1;
/// Length of a pending enrollment's own Secret Key and Argon2id salt (the
/// sizes `umk.json` uses).
const PENDING_SECRET_KEY_LEN: usize = 32;
const PENDING_SALT_LEN: usize = 16;

/// A device enrollment request this host posted to a server's relay and has
/// not joined with yet (`vault/pending-enrollment.json`), so that a later
/// `ah credentials device enroll` resumes it instead of posting another one
/// (`specs/Self-Hosted-Fleet.md` § 3.6.1).
///
/// The device keypair's private half is protected exactly as a joined
/// device's is in `this-device.json` and `umk.json`: wrapped under a Root
/// Unlock Key derived from the passphrase the operator chose for this device
/// (Argon2id Two-Secret Key Derivation with a Secret Key and salt of its own,
/// stored beside it), in an owner-only file in the owner-only vault directory.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PendingDeviceEnrollment {
    /// On-disk format version.
    pub version: u8,
    /// The server whose relay holds the request (its base URL).
    pub server: String,
    /// The request as posted (public keys, name, fingerprint, self-signature).
    pub request: EnrollmentRequest,
    /// The `--vault-fingerprint` pin the request was posted with, kept so that
    /// resuming without it still refuses a grant from another vault.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expect_vault_fingerprint: Option<String>,
    /// The invited devices of the roster of a vault this host held whose
    /// `umk.json` was gone (a dangling symlink) when the request was posted:
    /// the vault identity of the grant must have signed every one
    /// ([`identity_signed_all`]). Kept, like the fingerprint pin, so that it
    /// survives the roster being moved aside and a restart. Empty when the
    /// request is not pinned this way (an older file reads as empty).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub expect_vault_signed_devices: Vec<InvitedDeviceKeys>,
    /// When this host posted the request (Unix milliseconds).
    pub posted_at_ms: i64,
    /// Argon2id parameters (cost and salt) of the Root Unlock Key.
    pub kdf: Argon2Params,
    /// The Secret Key half of the Two-Secret Key Derivation.
    #[serde(with = "crate::hex::vec")]
    pub secret_key: Vec<u8>,
    /// The device X25519 private key wrapped under the Root Unlock Key.
    #[serde(with = "crate::hex::vec")]
    pub wrapped_x25519_secret: Vec<u8>,
    /// The device Ed25519 signing seed wrapped under the Root Unlock Key.
    #[serde(with = "crate::hex::vec")]
    pub wrapped_ed25519_seed: Vec<u8>,
}

impl PendingDeviceEnrollment {
    /// Seal `generated` (whose posted request is `request`) under `passphrase`.
    pub fn seal(
        generated: &GeneratedDevice,
        request: &EnrollmentRequest,
        server: &str,
        expect_vault_fingerprint: Option<&str>,
        posted_at_ms: i64,
        passphrase: &str,
    ) -> Result<Self> {
        if request.id != generated.id
            || request.x25519_public != generated.x25519_public()
            || request.ed25519_public != generated.ed25519_public()
        {
            return Err(VaultError::Malformed(
                "the enrollment request is for another device keypair",
            ));
        }
        let mut secret_key = vec![0u8; PENDING_SECRET_KEY_LEN];
        OsRng.fill_bytes(&mut secret_key);
        let mut salt = vec![0u8; PENDING_SALT_LEN];
        OsRng.fill_bytes(&mut salt);
        let kdf = Argon2Params::recommended(salt);
        let ruk = derive_root_unlock_key(passphrase.as_bytes(), &secret_key, &kdf)?;
        let wrapped_x25519_secret =
            wrap_dek(&ruk, &SymmetricKey::from_bytes(*generated.x25519_secret))?;
        let wrapped_ed25519_seed =
            wrap_dek(&ruk, &SymmetricKey::from_bytes(*generated.ed25519_seed))?;
        Ok(Self {
            version: PENDING_ENROLLMENT_FORMAT_VERSION,
            server: server.to_string(),
            request: request.clone(),
            expect_vault_fingerprint: expect_vault_fingerprint.map(str::to_string),
            expect_vault_signed_devices: Vec::new(),
            posted_at_ms,
            kdf,
            secret_key,
            wrapped_x25519_secret,
            wrapped_ed25519_seed,
        })
    }

    /// Open the sealed keypair with `passphrase`. A wrong passphrase fails
    /// with `Crypto(Decryption)`; keys that do not regenerate the request's
    /// public keys fail as malformed.
    pub fn open(&self, passphrase: &str) -> Result<GeneratedDevice> {
        if self.version != PENDING_ENROLLMENT_FORMAT_VERSION {
            return Err(VaultError::Malformed(
                "unsupported pending enrollment version",
            ));
        }
        let ruk = derive_root_unlock_key(passphrase.as_bytes(), &self.secret_key, &self.kdf)?;
        let x25519_secret = unwrap_dek(&ruk, &self.wrapped_x25519_secret)?;
        let ed25519_seed = unwrap_dek(&ruk, &self.wrapped_ed25519_seed)?;
        let generated = GeneratedDevice {
            id: self.request.id.clone(),
            keypair: DeviceKeypair {
                x25519: RecipientKeypair::from_secret_bytes(*x25519_secret.as_bytes()),
                ed25519: ProvenanceSigner::from_seed(*ed25519_seed.as_bytes()),
            },
            x25519_secret: Zeroizing::new(*x25519_secret.as_bytes()),
            ed25519_seed: Zeroizing::new(*ed25519_seed.as_bytes()),
        };
        if generated.x25519_public() != self.request.x25519_public
            || generated.ed25519_public() != self.request.ed25519_public
        {
            return Err(VaultError::Malformed(
                "the pending enrollment's keys do not match its request",
            ));
        }
        Ok(generated)
    }
}

// =============================================================================
// Enrollment request / upload payloads
// =============================================================================

/// Domain prefix the new device signs over to prove it controls its Ed25519
/// key and authored this enrollment request.
const ENROLL_SIGN_DOMAIN: &[u8] = b"AH/vault/device-enroll/v1";

/// An **enrollment request** produced by a *new* device, carrying only its
/// public keys, a chosen name, a fingerprint, and a self-signature. It contains
/// no secret material and is what a trusted device approves
/// ([`Vault::approve_enrollment`](crate::vault::Vault::approve_enrollment)).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EnrollmentRequest {
    /// The proposed device id.
    pub id: String,
    /// The proposed human-readable name.
    pub name: String,
    /// The new device's X25519 public key.
    #[serde(with = "crate::hex::array32")]
    pub x25519_public: [u8; 32],
    /// The new device's Ed25519 public key.
    #[serde(with = "crate::hex::array32")]
    pub ed25519_public: [u8; 32],
    /// The fingerprint of the public keys above, for out-of-band display.
    pub fingerprint: Fingerprint,
    /// The new device's Ed25519 self-signature over its own public keys,
    /// proving the requester holds the matching private key.
    #[serde(with = "crate::hex::vec")]
    pub self_signature: Vec<u8>,
}

impl EnrollmentRequest {
    /// Recompute the fingerprint from the carried public keys (do not trust the
    /// `fingerprint` field blindly — recompute and compare).
    pub fn computed_fingerprint(&self) -> Fingerprint {
        Fingerprint::from_public_keys(&self.x25519_public, &self.ed25519_public)
    }

    /// Verify the new device's self-signature over its public keys. A forged or
    /// tampered request fails here.
    pub fn verify_self_signature(&self) -> Result<()> {
        let verifier = ProvenanceVerifier::from_bytes(self.ed25519_public)?;
        let sig: [u8; 64] = self
            .self_signature
            .as_slice()
            .try_into()
            .map_err(|_| VaultError::Malformed("device self-signature has wrong length"))?;
        // Reuse the provenance signature scheme: sign the X25519 public key as
        // the "ciphertext" field under a device-enroll domain id.
        verifier
            .verify(ENROLL_SIGN_DOMAIN, 0, &self.x25519_public, 0, &sig)
            .map_err(|_| VaultError::Malformed("device self-signature did not verify"))
    }
}

/// Build an [`EnrollmentRequest`] from a freshly [generated device](generate_device).
/// The device signs its own X25519 public key with its Ed25519 key.
pub fn new_enrollment_request(gen: &GeneratedDevice, name: &str) -> EnrollmentRequest {
    let x25519_public = gen.x25519_public();
    let ed25519_public = gen.ed25519_public();
    let self_signature =
        gen.keypair.ed25519.sign(ENROLL_SIGN_DOMAIN, 0, &x25519_public, 0).to_vec();
    EnrollmentRequest {
        id: gen.id.clone(),
        name: name.to_string(),
        x25519_public,
        ed25519_public,
        fingerprint: Fingerprint::from_public_keys(&x25519_public, &ed25519_public),
        self_signature,
    }
}

/// The **upload payload** the (Pass B) platform enrollment endpoint will accept:
/// the device's public keys + the UMK wrapped to it + the inviter signature.
/// It is deliberately a plain struct (no network here) and carries **only**
/// ciphertext + public keys — never any plaintext UMK or private-key bytes.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EnrollmentUpload {
    /// The device id this payload enrolls.
    pub device_id: String,
    /// The device name.
    pub device_name: String,
    /// The device's X25519 public key.
    #[serde(with = "crate::hex::array32")]
    pub x25519_public: [u8; 32],
    /// The device's Ed25519 public key.
    #[serde(with = "crate::hex::array32")]
    pub ed25519_public: [u8; 32],
    /// The UMK wrapped to this device's X25519 public key (opaque ciphertext).
    #[serde(with = "crate::hex::vec")]
    pub wrapped_umk: Vec<u8>,
    /// The vault identity's Ed25519 signature over the device public keys
    /// (for the first device, the signature it makes over its own keys at
    /// creation; see [`DeviceRecord::inviter_signature`]).
    #[serde(with = "crate::hex::vec")]
    pub inviter_signature: Vec<u8>,
    /// The user identity X25519 public key (published with the first device).
    #[serde(with = "crate::hex::array32")]
    pub identity_x25519_public: [u8; 32],
    /// The user identity Ed25519 public key (published with the first device).
    #[serde(with = "crate::hex::array32")]
    pub identity_ed25519_public: [u8; 32],
}

impl EnrollmentUpload {
    /// Build the upload payload from a device record + the published identity
    /// public keys.
    pub fn from_record(record: &DeviceRecord, wrapped: &WrappedVault) -> Self {
        Self {
            device_id: record.id.clone(),
            device_name: record.name.clone(),
            x25519_public: record.x25519_public,
            ed25519_public: record.ed25519_public,
            wrapped_umk: record.wrapped_umk.clone(),
            inviter_signature: record.inviter_signature.clone(),
            identity_x25519_public: wrapped.x25519_public,
            identity_ed25519_public: wrapped.ed25519_public,
        }
    }
}

/// What an approving device hands a joining device so it can become a device
/// of the vault (Self-Hosted-Fleet G2, `specs/Self-Hosted-Fleet.md` § 3.6): the
/// [`EnrollmentUpload`] (the UMK wrapped to the joiner's device key, the
/// inviter's signature over the joiner's keys, the identity public keys), the
/// identity private keys wrapped under the UMK, and the device roster.
///
/// It is **ciphertext and public keys only**: the UMK is opened by the joiner's
/// device private key, the identity keys by the UMK, and nothing in it is
/// useful to the relay that carries it. The `ah-vault-enrollment-grant/v1`
/// document on the relay is this struct as JSON.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EnrollmentGrant {
    /// Always [`ENROLLMENT_GRANT_FORMAT`].
    pub format: String,
    /// The joiner's roster entry and the vault identity public keys.
    pub upload: EnrollmentUpload,
    /// The identity X25519 private key wrapped under the UMK.
    #[serde(with = "crate::hex::vec")]
    pub wrapped_x25519_secret: Vec<u8>,
    /// The identity Ed25519 signing seed wrapped under the UMK.
    #[serde(with = "crate::hex::vec")]
    pub wrapped_ed25519_seed: Vec<u8>,
    /// The roster after the approval (it includes the joiner).
    pub roster: DeviceRoster,
}

/// The `format` tag of an [`EnrollmentGrant`].
pub const ENROLLMENT_GRANT_FORMAT: &str = "ah-vault-enrollment-grant/v1";

impl EnrollmentGrant {
    /// The fingerprint of the vault identity (not of a device): what a joining
    /// device shows so the operator can compare it with `ah credentials device
    /// list` on a device they trust, which defeats a relay that answers a
    /// request with a vault of its own making.
    pub fn vault_fingerprint(&self) -> Fingerprint {
        Fingerprint::from_public_keys(
            &self.upload.identity_x25519_public,
            &self.upload.identity_ed25519_public,
        )
    }
}

// =============================================================================
// Inviter signature over a new device key
// =============================================================================

/// Domain prefix an inviter signs over when authorizing a new device.
const INVITER_SIGN_DOMAIN: &[u8] = b"AH/vault/device-invite/v1";

/// Sign a new device's public keys with the inviter's identity Ed25519 key
/// (design §"the inviter **signs** the new device key with their Ed25519 key").
pub fn sign_device_invite(
    inviter: &ProvenanceSigner,
    x25519_public: &[u8; 32],
    ed25519_public: &[u8; 32],
) -> [u8; 64] {
    let mut msg = Vec::with_capacity(64);
    msg.extend_from_slice(x25519_public);
    msg.extend_from_slice(ed25519_public);
    inviter.sign(INVITER_SIGN_DOMAIN, 0, &msg, 0)
}

/// Verify an inviter signature over a device's public keys against the inviter's
/// identity Ed25519 public key.
pub fn verify_device_invite(
    inviter_ed25519_public: &[u8; 32],
    x25519_public: &[u8; 32],
    ed25519_public: &[u8; 32],
    signature: &[u8],
) -> Result<()> {
    let verifier = ProvenanceVerifier::from_bytes(*inviter_ed25519_public)?;
    let sig: [u8; 64] = signature
        .try_into()
        .map_err(|_| VaultError::Malformed("inviter signature has wrong length"))?;
    let mut msg = Vec::with_capacity(64);
    msg.extend_from_slice(x25519_public);
    msg.extend_from_slice(ed25519_public);
    verifier
        .verify(INVITER_SIGN_DOMAIN, 0, &msg, 0, &sig)
        .map_err(|_| VaultError::Malformed("inviter signature did not verify"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vault::Vault;
    use ah_vault_crypto::CryptoError;
    use ah_vault_crypto::wrap::unwrap_with_recipient as unwrap_umk_with_device;

    /// A pending enrollment opens, with the passphrase it was sealed under, to
    /// the same device (id and both keys); another passphrase opens nothing; a
    /// request for other keys is never sealed with this keypair; and the vault
    /// saves it owner-only, reads it back and clears it.
    #[test]
    fn pending_enrollment_round_trips_under_its_passphrase_only() {
        let generated = generate_device();
        let request = new_enrollment_request(&generated, "joiner");
        let pending = PendingDeviceEnrollment::seal(
            &generated,
            &request,
            "https://hub.example.test",
            Some("ABCD:ABCD:ABCD:ABCD"),
            1,
            "joiner-passphrase",
        )
        .expect("seal");
        let opened = pending.open("joiner-passphrase").expect("open");
        assert_eq!(opened.id, generated.id);
        assert_eq!(opened.x25519_public(), generated.x25519_public());
        assert_eq!(opened.ed25519_public(), generated.ed25519_public());
        assert!(matches!(
            pending.open("another-passphrase"),
            Err(VaultError::Crypto(CryptoError::Decryption))
        ));
        let other = new_enrollment_request(&generate_device(), "other");
        assert!(
            PendingDeviceEnrollment::seal(&generated, &other, "s", None, 1, "p").is_err(),
            "a request for other keys is refused"
        );

        let dir = tempfile::tempdir().expect("tempdir");
        let vault = Vault::open(dir.path().join("credentials"));
        assert!(vault.pending_enrollment().expect("read").is_none());
        vault.save_pending_enrollment(&pending).expect("save");
        let read = vault.pending_enrollment().expect("read").expect("saved");
        assert_eq!(read.request.id, request.id);
        assert_eq!(
            read.expect_vault_fingerprint.as_deref(),
            Some("ABCD:ABCD:ABCD:ABCD")
        );
        assert_eq!(
            read.open("joiner-passphrase").expect("open").id,
            generated.id
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(vault.pending_enrollment_path())
                .expect("stat")
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        vault.clear_pending_enrollment().expect("clear");
        vault.clear_pending_enrollment().expect("clearing twice is fine");
        assert!(vault.pending_enrollment().expect("read").is_none());
    }

    /// A realistic registry payload reused across device tests.
    fn payload() -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "agent": "codex",
            "account": "work",
            "auth": { "access_token": "sk-proj-DEVICE-TEST-abc123", "refresh_token": "rt_dev_998877" },
            "expiresAt": "2026-12-31T23:59:59Z"
        }))
        .expect("payload serializes")
    }

    fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
        if needle.is_empty() || needle.len() > haystack.len() {
            return false;
        }
        haystack.windows(needle.len()).any(|w| w == needle)
    }

    /// test_first_device_creates_vault_and_self_wraps_umk — the first device
    /// creates the UMK, wraps it to its OWN device public key (in addition to
    /// the passphrase path), the upload payload contains ONLY ciphertext +
    /// public keys (no plaintext UMK / private-key bytes), and the device can
    /// unwrap its own UMK back to the exact UMK.
    #[test]
    fn test_first_device_creates_vault_and_self_wraps_umk() {
        let dir = tempfile::tempdir().expect("tempdir");
        let creds = dir.path().join("credentials");
        let passphrase = "correct horse battery staple";

        let mut v = Vault::open(&creds);
        assert!(!v.is_initialized(), "no vault before first device");

        // First-device creation: UMK + identity keys + this device's keypair,
        // UMK wrapped under the passphrase path AND to the device pubkey.
        let upload = v.create_first_device(passphrase, "laptop").expect("create first device");
        assert!(v.is_initialized(), "vault initialized after first device");
        assert!(v.is_unlocked(), "session unlocked right after creation");

        // The roster holds exactly one device, epoch 1.
        let roster = v.read_devices().expect("read roster");
        assert_eq!(roster.devices.len(), 1, "exactly one enrolled device");
        assert_eq!(roster.umk_epoch, 1);
        let dev = &roster.devices[0];
        assert_eq!(dev.name, "laptop");
        assert_eq!(upload.device_id, dev.id);

        // The captured plaintext UMK (test-only accessor) and the device private
        // keys must NOT appear anywhere in the serialized upload payload.
        let umk_plain = v.debug_umk_bytes().expect("umk bytes for test assertion");
        let this = v.read_this_device().expect("this-device");
        let ruk = PassphraseBackend::from_wrapped(&v.read_wrapped().expect("wrapped"), passphrase)
            .root_unlock_key()
            .expect("ruk");
        let kp = this.unlock(&ruk).expect("unlock device keypair");

        let upload_json = serde_json::to_vec(&upload).expect("serialize upload");
        assert!(
            !contains_subslice(&upload_json, &umk_plain),
            "upload payload must not contain plaintext UMK bytes"
        );
        // The device private key bytes must not leak either. We cannot read the
        // raw secret out of the dalek type, but the wrapped-at-rest blobs and the
        // public keys are the only device-key material; assert the upload is
        // exactly the public keys + wrapped (sealed-to-device) UMK + signatures,
        // i.e. it round-trips and the wrapped_umk differs from the plaintext UMK.
        assert!(!upload.wrapped_umk.is_empty());
        assert_ne!(
            upload.wrapped_umk.as_slice(),
            umk_plain.as_slice(),
            "wrapped UMK is ciphertext, not the plaintext UMK"
        );
        assert_eq!(upload.x25519_public, dev.x25519_public);
        assert_eq!(upload.ed25519_public, dev.ed25519_public);

        // The device can unwrap its OWN wrapped UMK back to the exact UMK.
        let recovered = unwrap_umk_with_device(&kp.x25519, &dev.wrapped_umk)
            .expect("device unwraps its own UMK");
        assert_eq!(
            recovered.as_bytes().as_slice(),
            umk_plain.as_slice(),
            "device-unwrapped UMK equals the vault UMK"
        );

        // A different device's keypair cannot unwrap this device's UMK.
        let other = generate_device();
        assert!(
            matches!(
                unwrap_umk_with_device(&other.keypair.x25519, &dev.wrapped_umk),
                Err(CryptoError::Decryption)
            ),
            "a foreign device key must not unwrap the UMK"
        );

        // Fingerprint derivation is deterministic from the public keys.
        let fp = Fingerprint::from_public_keys(&dev.x25519_public, &dev.ed25519_public);
        assert_eq!(fp, dev.fingerprint());
        assert_eq!(fp.digest_hex.len(), 64);
        assert!(fp.phrase.split(' ').count() == 6);
    }

    /// test_second_device_enrollment_rewrap_umk — a second device's enrollment
    /// request is approved by the first device (UMK re-wrapped to device 2);
    /// device 2 unwraps the SAME UMK; a tampered/mismatched fingerprint makes the
    /// approval abort with [`VaultError::FingerprintMismatch`].
    #[test]
    fn test_second_device_enrollment_rewrap_umk() {
        let dir = tempfile::tempdir().expect("tempdir");
        let creds = dir.path().join("credentials");
        let passphrase = "s3cret-passphrase-two-device";

        // Device 1 creates the vault.
        let mut v1 = Vault::open(&creds);
        v1.create_first_device(passphrase, "laptop").expect("create first device");
        let umk_plain = v1.debug_umk_bytes().expect("umk bytes");

        // Device 2 generates its keypair + enrollment request locally.
        let gen2 = generate_device();
        let request = new_enrollment_request(&gen2, "workstation");
        // The request is self-consistent (recomputed fingerprint + signature).
        assert_eq!(request.fingerprint, request.computed_fingerprint());
        request.verify_self_signature().expect("self-signature verifies");

        // The human reads the fingerprint off device 2 and confirms it on device
        // 1. Approval wraps the UMK to device 2 and adds it to the roster.
        let confirmed_fp = request.computed_fingerprint();
        let upload2 = v1
            .approve_enrollment(&request, &confirmed_fp)
            .expect("device 1 approves device 2");
        assert_eq!(upload2.device_id, gen2.id);

        // The roster now has two devices, epoch unchanged (no rotation on add).
        let roster = v1.read_devices().expect("read roster");
        assert_eq!(roster.devices.len(), 2);
        assert_eq!(roster.umk_epoch, 1, "enrollment does not rotate the UMK");

        // The inviter signature on device 2's record verifies against device 1's
        // identity Ed25519 public key.
        let wrapped = v1.read_wrapped().expect("wrapped");
        let dev2 = roster.get(&gen2.id).expect("device 2 in roster");
        verify_device_invite(
            &wrapped.ed25519_public,
            &dev2.x25519_public,
            &dev2.ed25519_public,
            &dev2.inviter_signature,
        )
        .expect("inviter signature verifies");

        // Device 2 unwraps the SAME UMK using its own private key.
        let recovered = unwrap_umk_with_device(&gen2.keypair.x25519, &dev2.wrapped_umk)
            .expect("device 2 unwraps UMK");
        assert_eq!(
            recovered.as_bytes().as_slice(),
            umk_plain.as_slice(),
            "device 2 obtains the same UMK device 1 holds"
        );

        // A tampered / mismatched fingerprint MUST abort the re-wrap. Build a
        // fingerprint for a different key and pass it as the confirmed value.
        let bogus = generate_device();
        let wrong_fp = bogus.fingerprint();
        let mut v1b = Vault::open(&creds);
        v1b.unlock(passphrase).expect("re-unlock device 1");
        let gen3 = generate_device();
        let request3 = new_enrollment_request(&gen3, "phone");
        let err = v1b
            .approve_enrollment(&request3, &wrong_fp)
            .expect_err("mismatched fingerprint must abort");
        assert!(
            matches!(err, VaultError::FingerprintMismatch),
            "expected FingerprintMismatch, got {err:?}"
        );
        // And the roster was not mutated by the aborted approval.
        assert_eq!(v1b.read_devices().expect("roster").devices.len(), 2);

        // A tampered request (public key altered after signing) fails the
        // self-signature check even with a "matching" confirmed fingerprint.
        let mut tampered = request3.clone();
        tampered.x25519_public[0] ^= 0x01;
        assert!(tampered.verify_self_signature().is_err());
    }

    /// test_device_revoke_rotates_umk — after revoking device 2, the UMK is
    /// rotated: the epoch bumps, remaining device(s) get the new UMK and can
    /// still open existing objects (DEKs re-wrapped), and device 2's OLD wrapped
    /// UMK no longer unwraps the new UMK.
    #[test]
    fn test_device_revoke_rotates_umk() {
        let dir = tempfile::tempdir().expect("tempdir");
        let creds = dir.path().join("credentials");
        let passphrase = "rotate-on-revoke-passphrase";
        let payload = payload();

        // Device 1 creates the vault and seals a credential object.
        let mut v1 = Vault::open(&creds);
        v1.create_first_device(passphrase, "laptop").expect("create first device");
        let dev1_id = v1.read_this_device().expect("this device").id;
        let obj_id =
            v1.seal_registry_credential("work", "codex", &payload).expect("seal credential");
        let old_umk = v1.debug_umk_bytes().expect("old umk");

        // Enroll device 2.
        let gen2 = generate_device();
        let request = new_enrollment_request(&gen2, "workstation");
        let fp = request.computed_fingerprint();
        v1.approve_enrollment(&request, &fp).expect("approve device 2");
        let dev2 = v1.read_devices().expect("roster").get(&gen2.id).expect("dev2").clone();

        // Sanity: before revocation device 2 can unwrap the (old) UMK.
        let umk_before = unwrap_umk_with_device(&gen2.keypair.x25519, &dev2.wrapped_umk)
            .expect("device 2 unwraps old UMK");
        assert_eq!(umk_before.as_bytes().as_slice(), old_umk.as_slice());

        // Revoke device 2 → drop its entry AND rotate the UMK.
        v1.revoke_device(&gen2.id).expect("revoke device 2");

        let roster = v1.read_devices().expect("roster after revoke");
        assert_eq!(roster.devices.len(), 1, "device 2 removed from roster");
        assert!(roster.get(&dev1_id).is_some(), "device 1 remains");
        assert_eq!(roster.umk_epoch, 2, "UMK rotated → epoch bumped");

        // The UMK actually changed.
        let new_umk = v1.debug_umk_bytes().expect("new umk");
        assert_ne!(new_umk, old_umk, "UMK rotated to fresh bytes");

        // Device 1 can STILL open the previously sealed object (its DEK was
        // re-wrapped from the old UMK to the new one).
        let opened = v1.open_object(&obj_id).expect("device 1 opens object post-rotation");
        assert_eq!(opened, payload, "object still opens, byte-identical");

        // Device 1 still unwraps the NEW UMK from its own (rewrapped) entry.
        let wrapped = v1.read_wrapped().expect("wrapped");
        let ruk = PassphraseBackend::from_wrapped(&wrapped, passphrase)
            .root_unlock_key()
            .expect("ruk");
        let this = v1.read_this_device().expect("this device");
        let kp1 = this.unlock(&ruk).expect("device 1 keypair");
        let dev1 = v1.read_devices().expect("roster").get(&dev1_id).expect("dev1").clone();
        let dev1_umk = unwrap_umk_with_device(&kp1.x25519, &dev1.wrapped_umk)
            .expect("device 1 unwraps new UMK");
        assert_eq!(dev1_umk.as_bytes().as_slice(), new_umk.as_slice());

        // The passphrase path still unlocks the (new) vault to the new UMK.
        let mut v_reopen = Vault::open(&creds);
        v_reopen.unlock(passphrase).expect("reopen unlock");
        assert_eq!(v_reopen.debug_umk_bytes().expect("umk"), new_umk);

        // CRITICAL: device 2's OLD wrapped UMK no longer yields the NEW UMK.
        // (It still decrypts to the OLD UMK bytes — the ciphertext is unchanged —
        // but that key can no longer open the rotated objects or the new
        // per-device entries, which is the revocation guarantee.)
        let stale = unwrap_umk_with_device(&gen2.keypair.x25519, &dev2.wrapped_umk)
            .expect("old ciphertext still decrypts to the OLD umk");
        assert_eq!(stale.as_bytes().as_slice(), old_umk.as_slice());
        assert_ne!(
            stale.as_bytes().as_slice(),
            new_umk.as_slice(),
            "revoked device's old UMK is NOT the rotated UMK"
        );
        // The revoked device's stale UMK cannot open the rotated object.
        let path = v1.paths().object_file(&obj_id);
        let bytes = std::fs::read(&path).expect("read object");
        let sealed: crate::object::SealedObject =
            serde_json::from_slice(&bytes).expect("parse object");
        assert!(
            matches!(
                sealed.open(&stale),
                Err(VaultError::Crypto(CryptoError::Decryption))
            ),
            "revoked device's old UMK must not open the rotated object"
        );

        // Revoking the last remaining device is refused.
        assert!(matches!(
            v1.revoke_device(&dev1_id),
            Err(VaultError::LastDevice)
        ));
    }

    // --- Signed, versioned roster ---------------------------------------------

    /// A vault identity for roster tests: its signer and an X25519 public key.
    fn test_identity() -> (ProvenanceSigner, [u8; 32]) {
        let mut x25519_public = [0u8; 32];
        OsRng.fill_bytes(&mut x25519_public);
        (ProvenanceSigner::generate(), x25519_public)
    }

    /// An entry for a fresh device, signed by `identity` (or unsigned).
    fn test_entry(identity: Option<&ProvenanceSigner>, name: &str) -> DeviceRecord {
        let device = generate_device();
        let inviter_signature = identity
            .map(|identity| {
                sign_device_invite(identity, &device.x25519_public(), &device.ed25519_public())
                    .to_vec()
            })
            .unwrap_or_default();
        DeviceRecord {
            id: device.id.clone(),
            name: name.to_string(),
            x25519_public: device.x25519_public(),
            ed25519_public: device.ed25519_public(),
            wrapped_umk: vec![7; 80],
            inviter_signature,
            self_enrolled: false,
        }
    }

    /// Sign `roster` as a whole without the vault's own refusal to sign over
    /// an unverified entry: what a roster that lists one would look like if a
    /// holder of the identity key signed it anyway.
    fn sign_regardless(roster: &mut DeviceRoster, identity: &ProvenanceSigner, x25519: &[u8; 32]) {
        roster.roster_version += 1;
        let ed25519 = identity.verifying_key().to_bytes();
        let context = roster.signed_context(x25519, &ed25519);
        roster.signature = identity.sign_context(ROSTER_SIGN_LABEL, &context).to_vec();
    }

    /// `verify` checks every entry on its own: a roster signed as a whole by
    /// the vault identity is still refused when one of its entries carries no
    /// signature of that identity (and the refusal names that entry), and
    /// when an entry carries a signature of another identity.
    #[test]
    fn roster_verify_checks_every_entry_even_under_a_valid_roster_signature() {
        let (identity, x25519) = test_identity();
        let ed25519 = identity.verifying_key().to_bytes();
        let stranger = ProvenanceSigner::generate();
        for planted in [
            test_entry(None, "planted"),
            test_entry(Some(&stranger), "planted"),
        ] {
            let mut roster = DeviceRoster::default();
            roster.devices.push(test_entry(Some(&identity), "genuine"));
            roster.devices.push(planted.clone());
            sign_regardless(&mut roster, &identity, &x25519);
            roster
                .verify_signature(&x25519, &ed25519)
                .expect("the roster signature verifies");
            let refused = roster.verify(&x25519, &ed25519);
            assert!(
                matches!(&refused, Err(VaultError::RosterRefused(reason)) if reason.contains(&planted.id)),
                "{refused:?}"
            );
        }
        let mut clean = DeviceRoster::default();
        clean.devices.push(test_entry(Some(&identity), "a"));
        clean.devices.push(test_entry(Some(&identity), "b"));
        clean.advance_and_sign(&identity, &x25519, "a").expect("sign");
        clean
            .verify(&x25519, &ed25519)
            .expect("a roster the vault signed throughout verifies");
    }

    /// The whole-roster signature covers every field: changing any one of
    /// them, or checking it against another vault's identity, fails it; and
    /// an unsigned roster, a roster of another format, and one that lists a
    /// device id twice are refused.
    #[test]
    fn roster_signature_covers_every_field() {
        let (identity, x25519) = test_identity();
        let ed25519 = identity.verifying_key().to_bytes();
        let mut roster = DeviceRoster::default();
        roster.devices.push(test_entry(Some(&identity), "a"));
        roster.devices.push(test_entry(Some(&identity), "b"));
        roster.devices[0].self_enrolled = true;
        roster.advance_and_sign(&identity, &x25519, "signer").expect("sign");
        roster.verify(&x25519, &ed25519).expect("verifies as signed");

        type Change = fn(&mut DeviceRoster);
        let changes: [(&str, Change); 12] = [
            ("format version", |r| r.version = r.version.wrapping_add(1)),
            ("roster version", |r| r.roster_version += 1),
            ("umk epoch", |r| r.umk_epoch += 1),
            ("signer", |r| r.signed_by.push('x')),
            ("device id", |r| r.devices[1].id.push('0')),
            ("device name", |r| r.devices[1].name.push('x')),
            ("x25519 key", |r| r.devices[1].x25519_public[0] ^= 1),
            ("ed25519 key", |r| r.devices[1].ed25519_public[0] ^= 1),
            ("wrapped UMK", |r| r.devices[1].wrapped_umk[0] ^= 1),
            ("inviter signature", |r| {
                r.devices[1].inviter_signature[0] ^= 1
            }),
            ("self-enrolled marker", |r| {
                r.devices[0].self_enrolled = false
            }),
            ("entry order", |r| r.devices.swap(0, 1)),
        ];
        for (what, change) in changes {
            let mut changed = roster.clone();
            change(&mut changed);
            assert!(
                changed.verify_signature(&x25519, &ed25519).is_err(),
                "changing the {what} must break the roster signature"
            );
        }
        let (_, other_x25519) = test_identity();
        assert!(
            roster.verify_signature(&other_x25519, &ed25519).is_err(),
            "another vault"
        );
        let other = ProvenanceSigner::generate().verifying_key().to_bytes();
        assert!(roster.verify(&x25519, &other).is_err(), "another identity");

        let mut unsigned = roster.clone();
        unsigned.signature.clear();
        assert!(matches!(
            unsigned.verify(&x25519, &ed25519),
            Err(VaultError::RosterRefused(_))
        ));
        let mut duplicated = roster.clone();
        let copy = duplicated.devices[1].clone();
        duplicated.devices.push(copy);
        sign_regardless(&mut duplicated, &identity, &x25519);
        assert!(
            matches!(duplicated.verify(&x25519, &ed25519), Err(VaultError::RosterRefused(r)) if r.contains("twice"))
        );
    }

    /// The vault never signs a roster that lists an entry it did not sign,
    /// and the version only grows by one per signed change.
    #[test]
    fn roster_signing_refuses_an_unverified_entry_and_advances_the_version() {
        let (identity, x25519) = test_identity();
        let mut roster = DeviceRoster::default();
        roster.devices.push(test_entry(Some(&identity), "a"));
        roster.advance_and_sign(&identity, &x25519, "a").expect("sign");
        assert_eq!(roster.roster_version, 1);
        roster.advance_and_sign(&identity, &x25519, "a").expect("sign");
        assert_eq!(roster.roster_version, 2);

        let planted = test_entry(None, "planted");
        roster.devices.push(planted.clone());
        let before = roster.clone();
        let refused = roster.advance_and_sign(&identity, &x25519, "a");
        assert!(
            matches!(&refused, Err(VaultError::UnverifiedDevices(ids)) if ids == &vec![planted.id.clone()]),
            "{refused:?}"
        );
        assert_eq!(
            roster.roster_version, before.roster_version,
            "nothing changed"
        );
        assert_eq!(roster.signature, before.signature, "nothing changed");
    }

    /// A first device signs its own entry at creation and is marked
    /// self-enrolled, so every entry verifies, while the roster pin
    /// (`invited_device_keys`) still counts only invited devices.
    #[test]
    fn roster_of_a_new_vault_is_signed_throughout() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut vault = Vault::open(dir.path().join("credentials"));
        vault.create_first_device("roster-first-device", "laptop").expect("create");
        let wrapped = vault.read_wrapped().expect("wrapped");
        let roster = vault.read_devices().expect("roster");
        assert_eq!(roster.roster_version, 1);
        assert!(roster.devices[0].self_enrolled);
        roster
            .verify(&wrapped.x25519_public, &wrapped.ed25519_public)
            .expect("verifies");
        assert!(
            roster.invited_device_keys().is_empty(),
            "the first device was not invited"
        );
    }
}
