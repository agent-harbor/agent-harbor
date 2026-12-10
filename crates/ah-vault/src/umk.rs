// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! User Master Key (UMK) lifecycle and user identity keypairs.
//!
//! This module implements layers 1–3 of the design's key hierarchy on top of the
//! M0 [`ah_vault_crypto`] primitives — it adds **no new crypto**:
//!
//! 1. **Root Unlock Key (RUK)** — derived from the passphrase + a high-entropy,
//!    client-only **Secret Key** via Argon2id Two-Secret Key Derivation
//!    ([`ah_vault_crypto::kdf::derive_root_unlock_key`]). Never stored.
//! 2. **User Master Key (UMK)** — a random 256-bit key
//!    ([`ah_vault_crypto::SymmetricKey`]). Stored only as ciphertext, wrapped
//!    under the RUK with [`ah_vault_crypto::envelope::wrap_dek`] (the UMK's 32
//!    bytes are sealed under the RUK as if it were a DEK under a KEK).
//! 3. **User identity keypairs** — an X25519 keypair (receiving wrapped keys)
//!    and an Ed25519 keypair (signing). Their private/seed bytes are wrapped
//!    under the **UMK** (again via `wrap_dek`); the public keys are stored in the
//!    clear (they are publishable).
//!
//! The wrapped material plus the Argon2id parameters and the X25519/Ed25519
//! public keys are serialized to `vault/umk.json` ([`WrappedVault`]). The Secret
//! Key is *also* persisted next to the wrapped UMK in this local single-user M1
//! (it is the local-device "second secret"); in later milestones it migrates into
//! an OS-keystore / TPM / Emergency-Kit unlock path. It is never sent anywhere.

use crate::error::{Result, VaultError};
use ah_vault_crypto::SymmetricKey;
use ah_vault_crypto::envelope::{unwrap_dek, wrap_dek};
use ah_vault_crypto::kdf::{Argon2Params, derive_root_unlock_key};
use ah_vault_crypto::sign::ProvenanceSigner;
use ah_vault_crypto::wrap::{RecipientKeypair, RecipientPublicKey};
use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};
use zeroize::Zeroize;

/// Length in bytes of the high-entropy client Secret Key (>= 128 bits; we use
/// 256 bits to comfortably exceed the design floor).
const SECRET_KEY_LEN: usize = 32;
/// Length of the per-vault Argon2id salt.
const SALT_LEN: usize = 16;
/// Current on-disk format version for [`WrappedVault`].
const WRAPPED_VAULT_VERSION: u8 = 1;

/// The unlocked identity material: the UMK plus the user's two private keypairs.
/// All secret material zeroizes on drop (the keypairs via their dalek backing
/// types; the UMK via [`SymmetricKey`]).
pub struct UnlockedVault {
    /// The User Master Key (root of all personal-secret DEK wrapping).
    pub umk: SymmetricKey,
    /// The X25519 identity keypair (receiving wrapped keys).
    pub x25519: RecipientKeypair,
    /// The Ed25519 identity signer (credential provenance).
    pub ed25519: ProvenanceSigner,
}

impl core::fmt::Debug for UnlockedVault {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("UnlockedVault").finish_non_exhaustive()
    }
}

/// The serialized, on-disk wrapped vault (`vault/umk.json`). Contains **only**
/// ciphertext, public keys, KDF parameters, and the local Secret Key — never the
/// plaintext UMK or plaintext private keys.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WrappedVault {
    /// On-disk format version.
    pub version: u8,
    /// Argon2id Two-Secret Key Derivation parameters (cost + salt), stored so
    /// costs can be raised later without breaking old vaults.
    pub kdf: Argon2Params,
    /// High-entropy client Secret Key (the "second secret" of 2SKD). Local to
    /// this device; never uploaded to any platform.
    #[serde(with = "crate::hex::vec")]
    pub secret_key: Vec<u8>,
    /// The UMK wrapped under the RUK.
    #[serde(with = "crate::hex::vec")]
    pub wrapped_umk: Vec<u8>,
    /// The X25519 identity private key wrapped under the UMK.
    #[serde(with = "crate::hex::vec")]
    pub wrapped_x25519_secret: Vec<u8>,
    /// The Ed25519 identity signing seed wrapped under the UMK.
    #[serde(with = "crate::hex::vec")]
    pub wrapped_ed25519_seed: Vec<u8>,
    /// The X25519 identity public key (publishable).
    #[serde(with = "crate::hex::array32")]
    pub x25519_public: [u8; 32],
    /// The Ed25519 identity public key (publishable).
    #[serde(with = "crate::hex::array32")]
    pub ed25519_public: [u8; 32],
}

impl WrappedVault {
    /// Create a brand-new vault: generate the Secret Key, UMK, and identity
    /// keypairs, then wrap everything under the passphrase-derived RUK / the UMK.
    ///
    /// Returns the serializable [`WrappedVault`] (to persist) alongside the live
    /// [`UnlockedVault`] (so the caller need not immediately re-unlock).
    pub fn create(passphrase: &str) -> Result<(Self, UnlockedVault)> {
        // High-entropy, client-only Secret Key + per-vault salt.
        let mut secret_key = vec![0u8; SECRET_KEY_LEN];
        OsRng.fill_bytes(&mut secret_key);
        let mut salt = vec![0u8; SALT_LEN];
        OsRng.fill_bytes(&mut salt);
        let kdf = Argon2Params::recommended(salt);

        // RUK = Argon2id(passphrase) XOR-combined with the Secret Key.
        let ruk = derive_root_unlock_key(passphrase.as_bytes(), &secret_key, &kdf)?;

        // Fresh random UMK; wrap it under the RUK.
        let umk = SymmetricKey::generate();
        let wrapped_umk = wrap_dek(&ruk, &umk)?;

        // Identity keypairs. We generate the raw private bytes here (so we own
        // them and can wrap them under the UMK) and build the dalek-backed
        // keypairs via the crypto layer's `from_*` constructors — no new crypto
        // and no accessors added to `ah-vault-crypto`.
        let mut x25519_secret = [0u8; 32];
        OsRng.fill_bytes(&mut x25519_secret);
        let mut ed25519_seed = [0u8; 32];
        OsRng.fill_bytes(&mut ed25519_seed);

        let x25519 = RecipientKeypair::from_secret_bytes(x25519_secret);
        let ed25519 = ProvenanceSigner::from_seed(ed25519_seed);

        let wrapped_x25519_secret = wrap_dek(&umk, &SymmetricKey::from_bytes(x25519_secret))?;
        let wrapped_ed25519_seed = wrap_dek(&umk, &SymmetricKey::from_bytes(ed25519_seed))?;

        // Wipe the raw private bytes; the wrapped copies + live keypairs remain.
        x25519_secret.zeroize();
        ed25519_seed.zeroize();

        let wrapped = WrappedVault {
            version: WRAPPED_VAULT_VERSION,
            kdf,
            secret_key,
            wrapped_umk,
            wrapped_x25519_secret,
            wrapped_ed25519_seed,
            x25519_public: x25519.public().to_bytes(),
            ed25519_public: ed25519.verifying_key().to_bytes(),
        };

        let unlocked = UnlockedVault {
            umk,
            x25519,
            ed25519,
        };
        Ok((wrapped, unlocked))
    }

    /// Unlock the vault with the passphrase: re-derive the RUK from the stored
    /// KDF params + Secret Key, unwrap the UMK, then unwrap the identity private
    /// keys under the UMK. A wrong passphrase yields
    /// [`VaultError::Crypto`]`(Decryption)`.
    pub fn unlock(&self, passphrase: &str) -> Result<UnlockedVault> {
        if self.version != WRAPPED_VAULT_VERSION {
            return Err(VaultError::Malformed("unsupported wrapped-vault version"));
        }
        let ruk = derive_root_unlock_key(passphrase.as_bytes(), &self.secret_key, &self.kdf)?;
        let umk = unwrap_dek(&ruk, &self.wrapped_umk)?;

        let x25519_secret = unwrap_dek(&umk, &self.wrapped_x25519_secret)?;
        let ed25519_seed = unwrap_dek(&umk, &self.wrapped_ed25519_seed)?;

        let x25519 = RecipientKeypair::from_secret_bytes(*x25519_secret.as_bytes());
        let ed25519 = ProvenanceSigner::from_seed(*ed25519_seed.as_bytes());

        // Sanity check: the unwrapped private keys must regenerate the stored
        // public keys, otherwise the on-disk material is inconsistent/tampered.
        if x25519.public().to_bytes() != self.x25519_public
            || ed25519.verifying_key().to_bytes() != self.ed25519_public
        {
            return Err(VaultError::Malformed(
                "identity public key does not match unwrapped private key",
            ));
        }

        Ok(UnlockedVault {
            umk,
            x25519,
            ed25519,
        })
    }

    /// Build the local wrapped vault of a device that **joins** an existing
    /// vault (Self-Hosted-Fleet G2): the UMK and the UMK-wrapped identity keys
    /// come from an approving device, and the joining device protects the UMK
    /// under its OWN passphrase with a fresh Secret Key and salt. The Secret
    /// Key never leaves the device, so a joined device unlocks with a
    /// passphrase of its own, exactly as the first device does.
    ///
    /// The identity keys are re-checked against the published public keys, so
    /// a grant whose wrapped keys do not belong to that identity is rejected
    /// here ([`VaultError::Malformed`]) instead of yielding a vault that
    /// cannot open its objects.
    pub fn join(
        passphrase: &str,
        umk: &SymmetricKey,
        wrapped_x25519_secret: Vec<u8>,
        wrapped_ed25519_seed: Vec<u8>,
        x25519_public: [u8; 32],
        ed25519_public: [u8; 32],
    ) -> Result<(Self, UnlockedVault)> {
        let mut secret_key = vec![0u8; SECRET_KEY_LEN];
        OsRng.fill_bytes(&mut secret_key);
        let mut salt = vec![0u8; SALT_LEN];
        OsRng.fill_bytes(&mut salt);
        let kdf = Argon2Params::recommended(salt);
        let ruk = derive_root_unlock_key(passphrase.as_bytes(), &secret_key, &kdf)?;
        let wrapped_umk = wrap_dek(&ruk, umk)?;
        let wrapped = WrappedVault {
            version: WRAPPED_VAULT_VERSION,
            kdf,
            secret_key,
            wrapped_umk,
            wrapped_x25519_secret,
            wrapped_ed25519_seed,
            x25519_public,
            ed25519_public,
        };
        let unlocked = wrapped.unlock_with_umk(umk.clone())?;
        Ok((wrapped, unlocked))
    }

    /// Re-wrap the UMK under a new passphrase (`ah credentials passphrase
    /// change`, CRED-AREQ12, `specs/Credential-Automation.md` § Changing the
    /// passphrase).
    ///
    /// The UMK is unwrapped with `current` (a wrong passphrase yields
    /// [`VaultError::Crypto`]) and checked against the identity public keys,
    /// then wrapped under the Root Unlock Key of `new` with a **fresh**
    /// Argon2id salt. The Secret Key, the cost parameters, the UMK itself and
    /// the UMK-wrapped identity keys are kept, so nothing sealed under the UMK
    /// changes. Returns the new wrapping together with the Root Unlock Keys of
    /// the current and the new passphrase, which wrap this device's keypair
    /// at rest as well ([`crate::ThisDevice::with_new_root_unlock_key`]).
    pub fn with_new_passphrase(
        &self,
        current: &str,
        new: &str,
    ) -> Result<(Self, SymmetricKey, SymmetricKey)> {
        if self.version != WRAPPED_VAULT_VERSION {
            return Err(VaultError::Malformed("unsupported wrapped-vault version"));
        }
        let current_ruk = derive_root_unlock_key(current.as_bytes(), &self.secret_key, &self.kdf)?;
        let umk = unwrap_dek(&current_ruk, &self.wrapped_umk)?;
        // The identity keys must regenerate the published public keys: a
        // wrapping that opens but does not belong to this identity is not
        // re-wrapped.
        self.unlock_with_umk(umk.clone())?;

        let mut salt = vec![0u8; SALT_LEN];
        OsRng.fill_bytes(&mut salt);
        let kdf = Argon2Params {
            salt,
            ..self.kdf.clone()
        };
        let new_ruk = derive_root_unlock_key(new.as_bytes(), &self.secret_key, &kdf)?;
        let wrapped_umk = wrap_dek(&new_ruk, &umk)?;
        let rewrapped = WrappedVault {
            version: self.version,
            kdf,
            secret_key: self.secret_key.clone(),
            wrapped_umk,
            wrapped_x25519_secret: self.wrapped_x25519_secret.clone(),
            wrapped_ed25519_seed: self.wrapped_ed25519_seed.clone(),
            x25519_public: self.x25519_public,
            ed25519_public: self.ed25519_public,
        };
        Ok((rewrapped, current_ruk, new_ruk))
    }

    /// The X25519 identity public key, for wrapping keys to this user.
    pub fn x25519_public(&self) -> RecipientPublicKey {
        RecipientPublicKey::from_bytes(self.x25519_public)
    }

    /// Reconstruct the [`UnlockedVault`] directly from an already-recovered UMK
    /// (e.g. unwrapped via an OS-keystore / TPM / passkey-PRF backend rather than
    /// the passphrase path). Unwraps the identity private keys under the UMK and
    /// verifies they regenerate the published public keys.
    pub fn unlock_with_umk(&self, umk: SymmetricKey) -> Result<UnlockedVault> {
        if self.version != WRAPPED_VAULT_VERSION {
            return Err(VaultError::Malformed("unsupported wrapped-vault version"));
        }
        let x25519_secret = unwrap_dek(&umk, &self.wrapped_x25519_secret)?;
        let ed25519_seed = unwrap_dek(&umk, &self.wrapped_ed25519_seed)?;

        let x25519 = RecipientKeypair::from_secret_bytes(*x25519_secret.as_bytes());
        let ed25519 = ProvenanceSigner::from_seed(*ed25519_seed.as_bytes());

        if x25519.public().to_bytes() != self.x25519_public
            || ed25519.verifying_key().to_bytes() != self.ed25519_public
        {
            return Err(VaultError::Malformed(
                "identity public key does not match UMK-unwrapped private key",
            ));
        }
        Ok(UnlockedVault {
            umk,
            x25519,
            ed25519,
        })
    }

    /// Re-wrap this vault under a freshly generated UMK, given the Root Unlock
    /// Key (re-derived from the unchanged passphrase path by the caller) and the
    /// *current* (old) UMK used to recover the identity private keys.
    ///
    /// Used by UMK rotation on device revocation (M3): the passphrase path and
    /// the identity keypairs are preserved, only the UMK changes. Returns the
    /// new [`WrappedVault`] to persist and the live [`UnlockedVault`] holding the
    /// new UMK plus the re-derived identity keypairs.
    pub fn rotate_umk(
        &self,
        ruk: &SymmetricKey,
        old_umk: &SymmetricKey,
    ) -> Result<(Self, UnlockedVault, SymmetricKey)> {
        let new_umk = SymmetricKey::generate();
        let (wrapped, unlocked) = self.rewrap_to_umk(ruk, old_umk, &new_umk)?;
        Ok((wrapped, unlocked, new_umk))
    }

    /// Re-wrap this vault under `new_umk`, a UMK another device rotated to
    /// and handed this one through the signed roster (or a fresh one, from
    /// [`Self::rotate_umk`]). As there, the passphrase path (`ruk`) and the
    /// identity keypairs are preserved, recovered under `old_umk`.
    pub fn rewrap_to_umk(
        &self,
        ruk: &SymmetricKey,
        old_umk: &SymmetricKey,
        new_umk: &SymmetricKey,
    ) -> Result<(Self, UnlockedVault)> {
        // Recover the identity private keys under the OLD UMK so we can re-wrap
        // them under the NEW UMK (the keypairs themselves are unchanged).
        let x25519_secret = unwrap_dek(old_umk, &self.wrapped_x25519_secret)?;
        let ed25519_seed = unwrap_dek(old_umk, &self.wrapped_ed25519_seed)?;

        let x25519 = RecipientKeypair::from_secret_bytes(*x25519_secret.as_bytes());
        let ed25519 = ProvenanceSigner::from_seed(*ed25519_seed.as_bytes());

        // Consistency: the recovered keys must regenerate the published publics.
        if x25519.public().to_bytes() != self.x25519_public
            || ed25519.verifying_key().to_bytes() != self.ed25519_public
        {
            return Err(VaultError::Malformed(
                "identity public key mismatch during UMK rotation",
            ));
        }

        let wrapped_umk = wrap_dek(ruk, new_umk)?;
        let wrapped_x25519_secret = wrap_dek(new_umk, &x25519_secret)?;
        let wrapped_ed25519_seed = wrap_dek(new_umk, &ed25519_seed)?;

        let wrapped = WrappedVault {
            version: WRAPPED_VAULT_VERSION,
            kdf: self.kdf.clone(),
            secret_key: self.secret_key.clone(),
            wrapped_umk,
            wrapped_x25519_secret,
            wrapped_ed25519_seed,
            x25519_public: self.x25519_public,
            ed25519_public: self.ed25519_public,
        };
        let unlocked = UnlockedVault {
            umk: new_umk.clone(),
            x25519,
            ed25519,
        };
        Ok((wrapped, unlocked))
    }
}

impl Drop for WrappedVault {
    fn drop(&mut self) {
        // The Secret Key is sensitive even though it is local-only.
        self.secret_key.zeroize();
    }
}
