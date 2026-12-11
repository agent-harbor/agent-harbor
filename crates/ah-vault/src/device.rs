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
//!   remaining devices (and the passphrase path) only. The revoked device's old
//!   wrapped UMK no longer opens the rotated vault.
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
    /// The inviter's Ed25519 signature over this device's public keys, proving
    /// a trusted device authorized the enrollment (provenance; design
    /// §"Device Enrollment and Trust"). Empty for the self-enrolled first device.
    #[serde(with = "crate::hex::vec", default)]
    pub inviter_signature: Vec<u8>,
}

impl DeviceRecord {
    /// The fingerprint of this device's published public keys.
    pub fn fingerprint(&self) -> Fingerprint {
        Fingerprint::from_public_keys(&self.x25519_public, &self.ed25519_public)
    }
}

/// The on-disk device roster (`vault/devices.json`): the full set of enrolled
/// devices for this vault. Server-readable metadata + opaque wrapped-UMK
/// ciphertext; never any plaintext key.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DeviceRoster {
    /// On-disk format version.
    pub version: u8,
    /// Current UMK epoch (incremented on every rotation). Starts at 1.
    pub umk_epoch: u64,
    /// Enrolled devices, keyed by device id.
    pub devices: Vec<DeviceRecord>,
}

impl Default for DeviceRoster {
    fn default() -> Self {
        Self {
            version: DEVICE_FORMAT_VERSION,
            umk_epoch: 1,
            devices: Vec::new(),
        }
    }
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
    /// every device but a self-enrolled first device. See
    /// [`InvitedDeviceKeys`].
    pub fn invited_device_keys(&self) -> Vec<InvitedDeviceKeys> {
        self.devices
            .iter()
            .filter(|device| !device.inviter_signature.is_empty())
            .map(|device| InvitedDeviceKeys {
                x25519_public: device.x25519_public,
                ed25519_public: device.ed25519_public,
                inviter_signature: device.inviter_signature.clone(),
            })
            .collect()
    }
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
    /// The inviter's Ed25519 signature over the device public keys (empty for a
    /// self-enrolled first device).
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
    /// The approving device's format for the vault, sealed for this joiner
    /// (hex): format 1, or format 2 on a vault the approving device migrated,
    /// under the UMK with the vault id and the joining device's id in its
    /// associated data, so the relay that carries the grant can neither
    /// forge it nor move it to another grant. A joiner that reads format 2
    /// starts migrated, whatever the relay serves its first pass
    /// ([`crate::Vault::join_with_grant`]). `None` in a grant from an
    /// earlier release, which a joiner refuses while
    /// [`crate::ENROLLMENT_FORMAT_MARKER_REQUIRED`] is on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format_marker: Option<String>,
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
}
