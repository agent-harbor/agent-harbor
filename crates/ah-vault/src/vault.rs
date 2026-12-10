// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The local single-user vault facade.
//!
//! [`Vault`] ties the on-disk layout ([`VaultPaths`]), the UMK lifecycle
//! ([`WrappedVault`]/[`UnlockedVault`]), the sealed-object encoding
//! ([`SealedObject`]), and the [`SyncState`] ledger together with synchronous
//! filesystem I/O. It deliberately performs **no network access** (that is M4)
//! and is purely additive over the `ah-credentials` registry — it only ever
//! reads/writes under `{credentials_dir}/vault/`.
//!
//! Backwards compatibility: if [`Vault::is_initialized`] is `false` (no
//! `vault/umk.json`), the vault is "logged out" and callers fall back to the
//! existing registry behavior. Construction never creates the `vault/`
//! directory; only [`Vault::create`] / [`Vault::seal_registry_credential`] do.

use crate::device::{
    DeviceRecord, DeviceRoster, ENROLLMENT_GRANT_FORMAT, EnrollmentGrant, EnrollmentRequest,
    EnrollmentUpload, Fingerprint, GeneratedDevice, InvitedDeviceKeys, PassphraseBackend,
    PendingDeviceEnrollment, Revocation, RosterAck, RosterAdoption, RosterAudit, RosterObservation,
    RosterRepair, RotationStatus, ThisDevice, generate_device, sign_device_invite,
    verify_device_invite,
};
use crate::error::{Result, VaultError};
use crate::object::{
    SealedObject, SyncState, object_id, payment_method_object_id, projection_object_id,
    session_credential_object_id, svc_object_id, validate_object_id,
};
use crate::paths::VaultPaths;
use crate::recovery::{CustodianShare, EmergencyKit, RecoveryConfig, RecoveryKey};
use crate::session::SessionCache;
use crate::team::{
    RemovalOutcome, SharedObject, TeamKey, TeamState, sanitize_team_id, validate_team_id,
};
use crate::umk::{UnlockedVault, WrappedVault};
use crate::unlock::{
    ClientRoot, HostCapabilities, OperatorPrivacyDefect, OsKeychainBackend, PasskeyPrfBackend,
    PasskeyUnlockContext, PrfDerivation, PrfRequest, RootUnlockKey, UnlockConfig, UnlockMethod,
    VAULT_RP_ID, WrappedUnlockEntry, generate_prf_salt, legacy_single_factor_root_unlock_key,
    unwrap_umk_with_ruk, wrap_umk_under_ruk,
};
use ah_vault_crypto::SymmetricKey;
use ah_vault_crypto::envelope::{unwrap_dek, wrap_dek};
use ah_vault_crypto::sign::ProvenanceSigner;
use ah_vault_crypto::wrap::{RecipientPublicKey, wrap_to_recipient};
use rand_core::{OsRng, RngCore};
use std::fs;
use std::path::Path;
use std::time::Duration;
use zeroize::Zeroize;

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

/// A vault object read from `vault/objects/<id>.json`, discriminated by kind.
///
/// Personal and shared objects share the same on-disk directory and the same
/// `id`-derived filename, so a reader that does not know the kind ahead of time
/// (e.g. the sync client iterating the ledger) gets back the correctly-typed
/// variant. A [`SharedObject`] is tried first because it is a strict superset of
/// [`SealedObject`]'s fields, so a personal object never mis-parses as shared.
#[derive(Debug, Clone)]
pub enum LocalObject {
    /// A personal sealed object (DEK wrapped under the UMK).
    Personal(SealedObject),
    /// A team-shared object (DEK wrapped under the Team Key, M7 provenance).
    Shared(SharedObject),
}

/// The local single-user vault rooted at a credentials storage directory.
#[derive(Debug)]
pub struct Vault {
    paths: VaultPaths,
    session: SessionCache,
    /// The passphrase captured at unlock/create time. Held in memory only while
    /// the session is unlocked so UMK rotation (device revocation) can re-derive
    /// the Root Unlock Key for the passphrase-path re-wrap; zeroized on lock.
    session_passphrase: Option<String>,
    /// The client root the **post-unlock** code runs in (TPWI M9, deliverable 5).
    ///
    /// `None` — the default — means the caller has made no claim, and every
    /// unlock proceeds exactly as it did before M9. When it is `Some`, every
    /// unlock path routes the recovered UMK through
    /// [`crate::unlock::deliver_unlocked_key`] before it is cached, so code AH
    /// can swap cannot receive the key even when the unlock itself succeeded.
    ///
    /// Default-`None` rather than default-deny on purpose: today's `ah` CLI is
    /// not a measured artifact — that is **M23** — and a default-deny would lock
    /// every existing user out rather than tell them the truth about their
    /// posture. The cost is that the gate is opt-in, recorded as an M9 residual.
    post_unlock_root: Option<ClientRoot>,
}

impl Vault {
    /// Open the vault rooted at `credentials_dir` (the same directory
    /// `ah-credentials`' `CredentialsConfig::storage_dir()` resolves to). It
    /// neither creates nor reads the vault; call
    /// [`is_initialized`](Vault::is_initialized) to learn whether a vault
    /// exists here.
    ///
    /// It does first finish or roll back a passphrase change that a process
    /// interrupted ([`crate::passphrase_change::recover_interrupted_change`],
    /// one `lstat` when there is none). That cannot fail here: when it does,
    /// [`read_wrapped`](Self::read_wrapped) and
    /// [`read_this_device`](Self::read_this_device), which every unlock goes
    /// through, try again and report the error.
    pub fn open(credentials_dir: impl Into<std::path::PathBuf>) -> Self {
        Self::open_with_session(credentials_dir.into(), SessionCache::new())
    }

    /// Open the vault with a custom session TTL (tests / short shells).
    pub fn open_with_ttl(credentials_dir: impl Into<std::path::PathBuf>, ttl: Duration) -> Self {
        Self::open_with_session(credentials_dir.into(), SessionCache::with_ttl(ttl))
    }

    fn open_with_session(credentials_dir: std::path::PathBuf, session: SessionCache) -> Self {
        let vault = Self {
            paths: VaultPaths::new(credentials_dir),
            session,
            session_passphrase: None,
            post_unlock_root: None,
        };
        // An error is reported by the readers (see `open`).
        let _ = vault.recover_interrupted_passphrase_change();
        vault
    }

    /// Finish or roll back a passphrase change a process interrupted on this
    /// store (CRED-AREQ12, `specs/Credential-Automation.md` § Changing the
    /// passphrase).
    pub fn recover_interrupted_passphrase_change(
        &self,
    ) -> Result<crate::passphrase_change::Recovery> {
        crate::passphrase_change::recover_interrupted_change(self.paths.credentials_dir())
    }

    /// Declare the client root the post-unlock code runs in (TPWI M9,
    /// deliverable 5).
    ///
    /// Once declared, every unlock — passphrase, OS keystore, TPM and passkey
    /// alike — routes the recovered UMK through
    /// [`crate::unlock::deliver_unlocked_key`], which refuses any root AH can
    /// replace. A caller that unlocks correctly and then hands the key to
    /// server-delivered code has reintroduced the compromise one step later, so
    /// the gate is on the way *out* as well as on the way in.
    pub fn with_post_unlock_root(mut self, root: ClientRoot) -> Self {
        self.post_unlock_root = Some(root);
        self
    }

    /// The declared post-unlock client root, if any.
    pub fn post_unlock_root(&self) -> Option<&ClientRoot> {
        self.post_unlock_root.as_ref()
    }

    /// Cache a freshly unlocked session, applying the deliverable-5 gate first.
    ///
    /// **Every** path that produces an unlocked session goes through here —
    /// passphrase, OS keystore, TPM, passkey, recovery key, first-device
    /// creation and UMK rotation alike. A gate that only covered the passkey
    /// path would be no gate at all: the point is that the *handler* is
    /// non-replaceable, and the handler does not change with the unlock method.
    ///
    /// It shares [`crate::unlock::client_root::ClientRoot::require_non_replaceable`]
    /// and the operation label with the public
    /// [`crate::unlock::deliver_unlocked_key`], so the rule has one
    /// implementation and the two entry points cannot drift.
    fn store_unlocked(&mut self, unlocked: crate::umk::UnlockedVault) -> Result<()> {
        if let Some(root) = &self.post_unlock_root {
            root.require_non_replaceable(crate::unlock::POST_UNLOCK_OPERATION)?;
        }
        self.session.store(unlocked);
        Ok(())
    }

    /// The resolved paths for this vault.
    pub fn paths(&self) -> &VaultPaths {
        &self.paths
    }

    /// True iff a vault has been initialized here ("logged in").
    pub fn is_initialized(&self) -> bool {
        self.paths.is_initialized()
    }

    /// Whether an unlocked session is currently cached.
    pub fn is_unlocked(&self) -> bool {
        self.session.is_unlocked()
    }

    /// Create a new vault under the passphrase unlock path, persisting the
    /// wrapped UMK + identity keys to `vault/umk.json`, and leave the session
    /// unlocked. Fails with [`VaultError::AlreadyExists`] if one already exists.
    pub fn create(&mut self, passphrase: &str) -> Result<()> {
        if self.is_initialized() {
            return Err(VaultError::AlreadyExists);
        }
        let (wrapped, unlocked) = WrappedVault::create(passphrase)?;
        self.ensure_vault_dir()?;
        self.write_wrapped(&wrapped)?;
        // Initialize an empty sync-state ledger alongside the UMK.
        let _ledger = self.lock_ledger()?;
        self.write_sync_state(&SyncState::default())?;
        self.store_unlocked(unlocked)?;
        self.session_passphrase = Some(passphrase.to_string());
        Ok(())
    }

    /// Unlock the vault with the passphrase, caching the session. A wrong
    /// passphrase yields [`VaultError::Crypto`]`(Decryption)`. Returns
    /// [`VaultError::NoVault`] when logged out.
    pub fn unlock(&mut self, passphrase: &str) -> Result<()> {
        let wrapped = self.read_wrapped()?;
        let unlocked = wrapped.unlock(passphrase)?;
        self.store_unlocked(unlocked)?;
        self.session_passphrase = Some(passphrase.to_string());
        Ok(())
    }

    /// Explicitly lock the session (zeroizing the cached UMK + keys, and the
    /// in-memory passphrase used for rotation re-wraps).
    pub fn lock(&mut self) {
        self.session.lock();
        if let Some(p) = self.session_passphrase.as_mut() {
            p.zeroize();
        }
        self.session_passphrase = None;
    }

    /// Borrow the unlocked vault, or [`VaultError::Locked`] if no live session.
    fn unlocked(&mut self) -> Result<&UnlockedVault> {
        self.session.get().ok_or(VaultError::Locked)
    }

    /// Read the wrapped-UMK blob, or [`VaultError::NoVault`] if absent.
    pub fn read_wrapped(&self) -> Result<WrappedVault> {
        self.recover_interrupted_passphrase_change()?;
        let path = self.paths.umk_file();
        if !path.is_file() {
            return Err(VaultError::NoVault);
        }
        let bytes = fs::read(&path).map_err(|e| VaultError::io(&path, e))?;
        Ok(serde_json::from_slice(&bytes)?)
    }

    // --- Co-enrolled unlock backends (M5) -----------------------------------

    /// Read the co-enrolled unlock configuration (`vault/unlock.json`),
    /// defaulting to an empty config (passphrase-only) when absent.
    pub fn read_unlock_config(&self) -> Result<UnlockConfig> {
        let path = self.paths.unlock_config_file();
        if !path.is_file() {
            return Ok(UnlockConfig::default());
        }
        let bytes = fs::read(&path).map_err(|e| VaultError::io(&path, e))?;
        Ok(serde_json::from_slice(&bytes)?)
    }

    /// Persist the co-enrolled unlock configuration.
    fn write_unlock_config(&self, config: &UnlockConfig) -> Result<()> {
        let path = self.paths.unlock_config_file();
        let json = serde_json::to_vec_pretty(config)?;
        write_private(&path, &json)
    }

    /// The full set of enrolled unlock methods (always includes the implicit
    /// passphrase path). For `unlock-method show`.
    pub fn unlock_methods(&self) -> Result<Vec<UnlockMethod>> {
        Ok(self.read_unlock_config()?.all_methods())
    }

    /// Enroll the **OS keystore** backend: mint a fresh RUK in the OS keystore,
    /// wrap the live UMK under it, and persist the entry. Requires an unlocked
    /// session. Re-enrolling replaces the prior keystore entry (rotation).
    ///
    /// The caller must have installed a `keyring` default store
    /// ([`crate::unlock::install_native_keystore`] in production, the mock in
    /// tests).
    pub fn enroll_os_keychain(&mut self) -> Result<()> {
        let umk = {
            let unlocked = self.unlocked()?;
            unlocked.umk.clone()
        };
        let mut config = self.read_unlock_config()?;
        let vault_id = config
            .entry(UnlockMethod::OsKeychain)
            .map(|e| e.vault_id.clone())
            .filter(|id| !id.is_empty())
            .unwrap_or_else(new_vault_id);

        let backend = OsKeychainBackend::new(vault_id.clone());
        let ruk = backend.provision_root_unlock_key()?;
        let wrapped_umk = wrap_umk_under_ruk(&ruk, &umk)?;

        config.upsert(
            WrappedUnlockEntry::new(UnlockMethod::OsKeychain, wrapped_umk).with_vault_id(vault_id),
        );
        // Policy: the resulting set must still satisfy co-enrollment.
        UnlockConfig::check_coenrollment(&config.all_methods())?;
        self.ensure_vault_dir()?;
        self.write_unlock_config(&config)
    }

    /// Enroll the **passkey-PRF** backend with the M9 two-factor derivation:
    /// `RUK = HKDF(PRF_output ‖ local_device_secret, "AH/vault/passkey-prf/v2")`.
    ///
    /// A fresh per-vault PRF salt is generated and persisted alongside the vault
    /// RP ID and the credential id, and the entry is marked
    /// [`PrfDerivation::TwoFactorV2`]. Requires an unlocked session, a
    /// vault-unlock credential under `vault.agent-harbor.com`, and a
    /// `local_device_secret` source running in a non-replaceable client root —
    /// enrollment from AH-served web code fails at
    /// [`crate::unlock::release_local_device_secret`] before anything is
    /// written.
    ///
    /// The resulting enrolled set must still satisfy the co-enrollment policy
    /// (passkey keeps a non-hardware fallback, e.g. the passphrase path).
    pub fn enroll_passkey(&mut self, context: &PasskeyUnlockContext<'_>) -> Result<()> {
        let umk = {
            let unlocked = self.unlocked()?;
            unlocked.umk.clone()
        };
        let mut config = self.read_unlock_config()?;
        let vault_id = self.passkey_vault_id(&config);
        let salt = generate_prf_salt();
        let backend = PasskeyPrfBackend::new(
            context.evaluator,
            context.device_secret,
            vault_id.clone(),
            context.credential.clone(),
            salt,
        )?;
        let ruk = backend.root_unlock_key()?;
        let wrapped_umk = wrap_umk_under_ruk(&ruk, &umk)?;

        config.upsert(
            WrappedUnlockEntry::new(UnlockMethod::Passkey, wrapped_umk)
                .with_vault_id(vault_id)
                .with_two_factor_passkey(&context.credential, &salt),
        );
        // CRITICAL POLICY: reject if this would leave passkey as the only path.
        UnlockConfig::check_coenrollment(&config.all_methods())?;
        self.ensure_vault_dir()?;
        self.write_unlock_config(&config)
    }

    /// Re-enroll an existing **single-factor (M5)** passkey entry onto the M9
    /// two-factor derivation (deliverable 6).
    ///
    /// Returns `Ok(true)` when a legacy entry was found and migrated,
    /// `Ok(false)` when there was nothing to migrate (no passkey entry, or one
    /// already on [`PrfDerivation::TwoFactorV2`]). Requires an unlocked session
    /// — the caller unlocks by *any* enrolled path first, including the legacy
    /// passkey path itself, and this re-wraps the live UMK under a fresh
    /// two-factor RUK.
    ///
    /// The old entry is **replaced**, not kept: leaving it in place would leave
    /// the vault unlockable by the PRF output alone, which is the whole defect.
    pub fn migrate_passkey_to_two_factor(
        &mut self,
        context: &PasskeyUnlockContext<'_>,
    ) -> Result<bool> {
        let config = self.read_unlock_config()?;
        let needs_migration = config.entry(UnlockMethod::Passkey).is_some_and(|e| {
            e.prf_derivation != PrfDerivation::TwoFactorV2 || e.rp_id != VAULT_RP_ID
        });
        if !needs_migration {
            return Ok(false);
        }
        // `enroll_passkey` upserts, so the legacy entry is overwritten in place
        // by a two-factor one: there is no window in which both exist.
        self.enroll_passkey(context)?;
        Ok(true)
    }

    /// Every operator-privacy defect the persisted unlock configuration carries
    /// (TPWI M9, deliverable 6).
    ///
    /// Empty means every enrolled path can support an operator-private claim.
    /// A non-empty result is what `ah credentials unlock-method show` renders and
    /// what forbids the `local_native_operator_private` consent copy.
    pub fn operator_privacy_defects(&self) -> Result<Vec<OperatorPrivacyDefect>> {
        Ok(self.read_unlock_config()?.operator_privacy_defects())
    }

    /// The stable per-vault id used for the passkey entry's
    /// `local_device_secret` binding. Reuses the OS-keystore id when one exists
    /// so a host has one vault identity, not one per backend.
    fn passkey_vault_id(&self, config: &UnlockConfig) -> String {
        config
            .entry(UnlockMethod::Passkey)
            .map(|e| e.vault_id.clone())
            .filter(|id| !id.is_empty())
            .or_else(|| {
                config
                    .entry(UnlockMethod::OsKeychain)
                    .map(|e| e.vault_id.clone())
                    .filter(|id| !id.is_empty())
            })
            .unwrap_or_else(new_vault_id)
    }

    /// Enroll the **TPM** backend (feature `tpm`): seal a fresh RUK to this
    /// host's TPM, wrap the live UMK under it, and persist the entry. Requires an
    /// unlocked session and a reachable TPM.
    #[cfg(tpm_backend)]
    pub fn enroll_tpm(&mut self) -> Result<()> {
        let umk = {
            let unlocked = self.unlocked()?;
            unlocked.umk.clone()
        };
        let mut config = self.read_unlock_config()?;
        let ruk = SymmetricKey::generate();
        let (_backend, sealed) = crate::unlock::TpmBackend::provision(&ruk)?;
        let wrapped_umk = wrap_umk_under_ruk(&ruk, &umk)?;

        config.upsert(
            WrappedUnlockEntry::new(UnlockMethod::Tpm, wrapped_umk).with_tpm_blob(
                sealed.public,
                sealed.private,
                sealed.pcrs,
            ),
        );
        UnlockConfig::check_coenrollment(&config.all_methods())?;
        self.ensure_vault_dir()?;
        self.write_unlock_config(&config)
    }

    /// Unlock the vault via a co-enrolled non-passphrase backend (OS keystore or
    /// passkey-PRF), caching the session. Returns [`VaultError::BackendUnavailable`]
    /// when the method is not enrolled. Used by `ah credentials unlock` for the
    /// passwordless paths.
    pub fn unlock_with_method(
        &mut self,
        method: UnlockMethod,
        passkey: Option<&PasskeyUnlockContext<'_>>,
    ) -> Result<()> {
        let wrapped = self.read_wrapped()?;
        let config = self.read_unlock_config()?;
        let entry = config.entry(method).ok_or(VaultError::BackendUnavailable(
            "unlock method is not enrolled on this vault",
        ))?;

        let ruk: RootUnlockKey = match method {
            UnlockMethod::OsKeychain => {
                OsKeychainBackend::new(entry.vault_id.clone()).root_unlock_key()?
            }
            UnlockMethod::Passkey => {
                let context = passkey.ok_or(VaultError::BackendUnavailable(
                    "passkey unlock requires a PRF evaluator and a local_device_secret source",
                ))?;
                let salt: [u8; 32] = entry.prf_salt.as_slice().try_into().map_err(|_| {
                    VaultError::Malformed("stored passkey PRF salt has wrong length")
                })?;
                passkey_entry_root_unlock_key(entry, context, &salt)?
            }
            UnlockMethod::Tpm => crate::unlock::TpmBackend::new(
                entry.tpm_sealed_public.clone(),
                entry.tpm_sealed_private.clone(),
                entry.tpm_pcr_binding.clone(),
            )
            .root_unlock_key()?,
            UnlockMethod::Password | UnlockMethod::Auto => {
                return Err(VaultError::BackendUnavailable(
                    "use unlock(passphrase) for the password path",
                ));
            }
        };

        let umk = unwrap_umk_with_ruk(&ruk, &entry.wrapped_umk)?;
        let unlocked = wrapped.unlock_with_umk(umk)?;
        self.store_unlocked(unlocked)?;
        Ok(())
    }

    /// Resolve `auto` (or report a chosen method) against probed host
    /// capabilities. `caps` is injectable so callers/tests control the probe.
    pub fn resolve_unlock_method(
        &self,
        requested: UnlockMethod,
        caps: &HostCapabilities,
    ) -> UnlockMethod {
        requested.resolve_auto(caps)
    }

    /// Record the operator's preferred unlock method (`unlock-method set`),
    /// without enrolling a backend (enrollment happens via the `enroll_*`
    /// methods). Persists the preference for `unlock-method show`.
    pub fn set_preferred_unlock_method(&mut self, method: UnlockMethod) -> Result<()> {
        let mut config = self.read_unlock_config()?;
        config.preferred = method;
        self.ensure_vault_dir()?;
        self.write_unlock_config(&config)
    }

    /// Drop a co-enrolled non-passphrase backend (`unlock-method set password`
    /// effectively, or explicit removal), refusing any change that would violate
    /// the co-enrollment policy. Removing the OS-keystore backend also clears its
    /// keystore entry.
    pub fn remove_unlock_backend(&mut self, method: UnlockMethod) -> Result<bool> {
        let mut config = self.read_unlock_config()?;
        // Clear external state for the keystore backend before forgetting it.
        if method == UnlockMethod::OsKeychain {
            if let Some(entry) = config.entry(UnlockMethod::OsKeychain) {
                let _ = OsKeychainBackend::new(entry.vault_id.clone()).remove();
            }
        }
        let removed = config.remove(method);
        // The remaining set must still satisfy the policy (removing a fallback
        // while a hardware path remains would be a violation).
        UnlockConfig::check_coenrollment(&config.all_methods())?;
        if removed {
            self.write_unlock_config(&config)?;
        }
        Ok(removed)
    }

    // --- Device enrollment / per-device UMK wrapping (M3) -------------------

    /// Create the vault as the **first device**: generate the UMK + identity
    /// keypairs (the M1 passphrase path), generate this host's device keypair,
    /// wrap the UMK **both** under the passphrase path and to the device's own
    /// X25519 public key, persist the roster + this-device record, and leave the
    /// session unlocked.
    ///
    /// Returns the [`EnrollmentUpload`] payload the (Pass B) platform endpoint
    /// will accept — carrying only ciphertext + public keys, never plaintext.
    pub fn create_first_device(
        &mut self,
        passphrase: &str,
        device_name: &str,
    ) -> Result<EnrollmentUpload> {
        if self.is_initialized() {
            return Err(VaultError::AlreadyExists);
        }
        // M1 vault material (UMK + identity keys, wrapped under the passphrase).
        let (wrapped, unlocked) = WrappedVault::create(passphrase)?;

        // This host's device keypair, sealed at rest under the passphrase RUK.
        let ruk = PassphraseBackend::from_wrapped(&wrapped, passphrase).root_unlock_key()?;
        let gen = generate_device();
        // The first device signs its own keys with the identity it just
        // created, so that every roster entry, this one included, proves the
        // vault vouched for it (a joining device refuses any entry that does
        // not).
        let signature = sign_device_invite(
            &unlocked.ed25519,
            &gen.x25519_public(),
            &gen.ed25519_public(),
        )
        .to_vec();
        let mut device_record =
            self.build_device_record(&gen, &unlocked.umk, device_name, signature)?;
        device_record.self_enrolled = true;
        let (this_device, _keypair) = gen.seal_at_rest(&ruk)?;

        let mut roster = DeviceRoster::default();
        roster.devices.push(device_record.clone());
        roster.advance_and_sign(&unlocked.ed25519, &wrapped.x25519_public, &this_device.id)?;

        // Persist everything.
        self.ensure_vault_dir()?;
        self.write_wrapped(&wrapped)?;
        let _ledger = self.lock_ledger()?;
        self.write_sync_state(&SyncState::default())?;
        self.write_devices(&roster)?;
        self.write_this_device(&this_device)?;
        self.store_unlocked(unlocked)?;
        self.session_passphrase = Some(passphrase.to_string());

        Ok(EnrollmentUpload::from_record(&device_record, &wrapped))
    }

    /// Approve an additional device's [`EnrollmentRequest`] from THIS (trusted,
    /// unlocked) device: verify the requester's self-signature, verify the
    /// operator-confirmed fingerprint against the request's actual public keys
    /// (a mismatch [aborts](VaultError::FingerprintMismatch)), wrap the UMK to
    /// the new device's X25519 public key, sign the new device key with this
    /// user's identity Ed25519 key, add it to the roster, and sign the roster
    /// as a whole at its next version.
    ///
    /// The roster this approval extends must verify first: this device's own
    /// entry is signed if it is not yet (a first device enrolled before
    /// rosters were signed), and any **other** entry whose inviter signature
    /// does not verify fails the approval with
    /// [`VaultError::UnverifiedDevices`] before anything is written. Such an
    /// entry may be one a relay planted, which a revocation made before
    /// revocations checked signatures has wrapped the UMK to; an approval
    /// would then ship the identity keys, wrapped under that UMK, through the
    /// same relay. [`Self::repair_device_roster`] clears it.
    ///
    /// Returns the [`EnrollmentUpload`] for the newly enrolled device.
    pub fn approve_enrollment(
        &mut self,
        request: &EnrollmentRequest,
        confirmed_fingerprint: &Fingerprint,
    ) -> Result<EnrollmentUpload> {
        // The requester must prove control of its own key.
        request.verify_self_signature()?;

        // Out-of-band fingerprint check against the request's ACTUAL public keys
        // (recomputed, never trusting the carried `fingerprint` field). This
        // defends against a malicious relay substituting a public key.
        let actual = request.computed_fingerprint();
        if !actual.matches(confirmed_fingerprint) {
            return Err(VaultError::FingerprintMismatch);
        }

        let mut roster = self.read_devices()?;
        let wrapped = self.read_wrapped()?;
        let own = self.own_device()?;
        let (umk, identity) = self.session_keys()?;

        roster.sign_own_entry(&identity, own.as_ref());
        let unverified = roster.unverified_device_ids(&wrapped.ed25519_public);
        if !unverified.is_empty() {
            return Err(VaultError::UnverifiedDevices(unverified));
        }

        // Wrap the live UMK to the new device + sign its key with our identity.
        let signature =
            sign_device_invite(&identity, &request.x25519_public, &request.ed25519_public).to_vec();
        let recipient = RecipientPublicKey::from_bytes(request.x25519_public);
        let wrapped_umk = wrap_to_recipient(&recipient, &umk)?;

        let record = DeviceRecord {
            id: request.id.clone(),
            name: request.name.clone(),
            x25519_public: request.x25519_public,
            ed25519_public: request.ed25519_public,
            wrapped_umk,
            inviter_signature: signature,
            self_enrolled: false,
        };
        // Replace any prior entry with the same id (idempotent re-approval).
        roster.devices.retain(|d| d.id != record.id);
        roster.devices.push(record.clone());
        roster.advance_and_sign(&identity, &wrapped.x25519_public, &signer_id(own.as_ref()))?;
        self.write_devices(&roster)?;

        Ok(EnrollmentUpload::from_record(&record, &wrapped))
    }

    /// [`approve_enrollment`](Self::approve_enrollment), returning the whole
    /// [`EnrollmentGrant`] the joining device needs (not only the roster
    /// upload): the identity private keys wrapped under the UMK and the
    /// updated roster ride along. Ciphertext and public keys only.
    pub fn approve_enrollment_grant(
        &mut self,
        request: &EnrollmentRequest,
        confirmed_fingerprint: &Fingerprint,
    ) -> Result<EnrollmentGrant> {
        let upload = self.approve_enrollment(request, confirmed_fingerprint)?;
        let wrapped = self.read_wrapped()?;
        Ok(EnrollmentGrant {
            format: ENROLLMENT_GRANT_FORMAT.to_string(),
            upload,
            wrapped_x25519_secret: wrapped.wrapped_x25519_secret.clone(),
            wrapped_ed25519_seed: wrapped.wrapped_ed25519_seed.clone(),
            roster: self.read_devices()?,
        })
    }

    /// Become a device of an existing vault from an approver's
    /// [`EnrollmentGrant`] (Self-Hosted-Fleet G2): the joining half of
    /// [`approve_enrollment_grant`](Self::approve_enrollment_grant).
    ///
    /// `generated` is the keypair whose [`EnrollmentRequest`] was approved. The
    /// grant is checked end to end before anything is written: it must name
    /// `generated`'s id, the UMK wrapped to it must open under its private key,
    /// the identity keys must open under that UMK and regenerate the published
    /// public keys, and the inviter signature over this device's keys must
    /// verify against the vault identity. This device then protects the UMK
    /// under `passphrase` (a fresh Secret Key stays local), seals its device
    /// keypair at rest under the same Root Unlock Key, writes the roster and a
    /// sync ledger, and leaves the session unlocked.
    ///
    /// Fails with [`VaultError::AlreadyExists`] on a host that is already a
    /// device of a vault, so a join never overwrites one.
    ///
    /// A host that holds a copy of a vault (`vault/umk.json`) without being
    /// one of its devices (no `vault/this-device.json`) may join **that**
    /// vault (`specs/Remote-LLM-Proxy-Held-Login-Custody.md` § The proxy
    /// host's vault device, decision Q49): the grant must carry the identity
    /// public keys of the copy, else the join fails with
    /// [`VaultError::Malformed`] and writes nothing. The copied `umk.json` is
    /// then replaced by this device's own wrapping of the grant's UMK under
    /// `passphrase`; the sealed objects and an existing sync ledger are kept.
    pub fn join_with_grant(
        &mut self,
        generated: GeneratedDevice,
        grant: &EnrollmentGrant,
        passphrase: &str,
    ) -> Result<()> {
        self.join_with_grant_inner(generated, grant, passphrase, false).map(|_| ())
    }

    /// [`join_with_grant`](Self::join_with_grant) for a host that may hold a
    /// vault of which it is not (or no longer provably) a device: a copied
    /// `umk.json`, possibly a symlink into a secrets mount, or a whole vault
    /// whose `this-device.json` the joining passphrase does not open
    /// (`specs/Self-Hosted-Fleet.md` §3.2.2).
    ///
    /// The grant is verified exactly as by `join_with_grant`, including that
    /// it is for the vault this host holds when its `umk.json` can be read.
    /// A `umk.json` that is a dangling symlink ([`Self::umk_is_dangling_symlink`])
    /// cannot be read and pins nothing here; the caller pins such a join by
    /// the roster ([`Self::held_vault_signed_devices`]), and the link is moved
    /// aside like any membership file, as the link, never followed.
    /// Only then are the files of this host's membership
    /// ([`VaultPaths::device_membership_files`]) **moved aside**: renamed,
    /// together, into a new `vault/displaced/<stamp>/` directory of the same
    /// vault directory (so the same filesystem), a symlink as the link itself,
    /// never followed, never written through and never deleted. This device's
    /// own vault is then written in their place; the sealed objects, the sync
    /// ledger and the team state stay, since they belong to the same vault. A
    /// write that fails after the move puts the moved files back.
    ///
    /// Returns the directory the files were moved to, or `None` when there
    /// was nothing to move. Unlike `join_with_grant` it does not refuse a
    /// host that has a `this-device.json`: the caller decides that the vault
    /// there is not this device's own ([`Self::opens_as_this_device`]).
    pub fn join_with_grant_moving_aside(
        &mut self,
        generated: GeneratedDevice,
        grant: &EnrollmentGrant,
        passphrase: &str,
    ) -> Result<Option<std::path::PathBuf>> {
        self.join_with_grant_inner(generated, grant, passphrase, true)
    }

    fn join_with_grant_inner(
        &mut self,
        generated: GeneratedDevice,
        grant: &EnrollmentGrant,
        passphrase: &str,
        move_aside: bool,
    ) -> Result<Option<std::path::PathBuf>> {
        // The identity of a vault this host already holds, which the grant
        // must match. Read through a symlinked `umk.json` (reading is safe;
        // only writing through one is not).
        let held_identity = if self.is_initialized() {
            if self.is_device() && !move_aside {
                return Err(VaultError::AlreadyExists);
            }
            let held = self.read_wrapped()?;
            Some((held.x25519_public, held.ed25519_public))
        } else {
            None
        };
        if grant.format != ENROLLMENT_GRANT_FORMAT {
            return Err(VaultError::Malformed("unsupported enrollment grant format"));
        }
        let upload = &grant.upload;
        if upload.device_id != generated.id
            || upload.x25519_public != generated.x25519_public()
            || upload.ed25519_public != generated.ed25519_public()
        {
            return Err(VaultError::Malformed(
                "the enrollment grant is for another device",
            ));
        }
        // The inviter signs this device's keys with the vault identity key;
        // verifying it against the grant's own identity key proves the grant
        // was made by a holder of that identity (the operator still compares
        // the vault fingerprint out of band).
        verify_device_invite(
            &upload.identity_ed25519_public,
            &upload.x25519_public,
            &upload.ed25519_public,
            &upload.inviter_signature,
        )?;
        if let Some((x25519_public, ed25519_public)) = held_identity {
            if x25519_public != upload.identity_x25519_public
                || ed25519_public != upload.identity_ed25519_public
            {
                return Err(VaultError::Malformed(
                    "the enrollment grant is for another vault than the one this host holds",
                ));
            }
        }
        // The roster came through the relay too, and it is what a later
        // revocation on this host wraps the new UMK to: every entry, not only
        // this device's, must carry the vault identity's signature, and the
        // roster as a whole must be as the approving device signed it
        // (`specs/Credential-Threat-Model.md` control 12). Checked before any
        // unwrapping, and before anything is written.
        grant.roster.verify(
            &upload.identity_x25519_public,
            &upload.identity_ed25519_public,
        )?;
        let Some(own_entry) = grant.roster.get(&upload.device_id) else {
            return Err(VaultError::Malformed(
                "the enrollment grant's roster does not list this device",
            ));
        };
        if own_entry.x25519_public != upload.x25519_public
            || own_entry.ed25519_public != upload.ed25519_public
            || own_entry.wrapped_umk != upload.wrapped_umk
            || own_entry.inviter_signature != upload.inviter_signature
        {
            return Err(VaultError::RosterRefused(
                "the roster's entry for this device is not the one the grant carries".to_string(),
            ));
        }
        self.refuse_older_roster(
            &grant.roster,
            &upload.identity_x25519_public,
            &upload.identity_ed25519_public,
        )?;
        let umk = ah_vault_crypto::wrap::unwrap_with_recipient(
            &generated.keypair.x25519,
            &upload.wrapped_umk,
        )?;
        let (wrapped, unlocked) = WrappedVault::join(
            passphrase,
            &umk,
            grant.wrapped_x25519_secret.clone(),
            grant.wrapped_ed25519_seed.clone(),
            upload.identity_x25519_public,
            upload.identity_ed25519_public,
        )?;
        let ruk = PassphraseBackend::from_wrapped(&wrapped, passphrase).root_unlock_key()?;
        let (this_device, _keypair) = generated.seal_at_rest(&ruk)?;

        // Everything is verified: only now is anything on disk changed.
        let displaced = if move_aside {
            self.move_membership_aside()?
        } else {
            None
        };
        let written = (|| -> Result<()> {
            self.ensure_vault_dir()?;
            self.write_wrapped(&wrapped)?;
            // A copied vault keeps its ledger: its sealed objects stay, and a
            // fresh ledger would take every one of them for a new object.
            if !self.paths.sync_state_file().is_file() {
                let _ledger = self.lock_ledger()?;
                self.write_sync_state(&SyncState::default())?;
            }
            self.write_devices(&grant.roster)?;
            self.write_this_device(&this_device)
        })();
        if let Err(error) = written {
            if let Some(dir) = &displaced {
                self.restore_displaced(dir);
            }
            return Err(error);
        }
        self.store_unlocked(unlocked)?;
        self.session_passphrase = Some(passphrase.to_string());
        Ok(displaced)
    }

    /// Whether the vault on this host is **this device's own** under
    /// `passphrase`: it has a `umk.json` the passphrase opens, a
    /// `this-device.json` whose keypair opens under the same Root Unlock Key,
    /// and a roster that lists that device with those keys.
    ///
    /// `Ok(false)` when the host is not a device at all, and when any of the
    /// three does not open or match: a copied `umk.json` placed over a
    /// device's own vault, a whole vault copied from another host under
    /// another passphrase, or a passphrase that is not this vault's. An
    /// `Err` is a file that cannot be read or parsed, which is not evidence
    /// either way. Costs one Argon2id derivation.
    pub fn opens_as_this_device(&self, passphrase: &str) -> Result<bool> {
        if !self.is_initialized() || !self.is_device() {
            return Ok(false);
        }
        let wrapped = self.read_wrapped()?;
        let this_device = self.read_this_device()?;
        let ruk = PassphraseBackend::from_wrapped(&wrapped, passphrase).root_unlock_key()?;
        match unwrap_umk_with_ruk(&ruk, &wrapped.wrapped_umk) {
            Ok(_) => {}
            Err(VaultError::Crypto(_)) => return Ok(false),
            Err(error) => return Err(error),
        }
        match this_device.unlock(&ruk) {
            Ok(_) => {}
            Err(VaultError::Crypto(_) | VaultError::Malformed(_)) => return Ok(false),
            Err(error) => return Err(error),
        }
        let roster = self.read_devices()?;
        Ok(roster.get(&this_device.id).is_some_and(|record| {
            record.x25519_public == this_device.x25519_public
                && record.ed25519_public == this_device.ed25519_public
        }))
    }

    /// Whether `passphrase` opens this store's passphrase wrappings: the UMK
    /// in `umk.json`, and this device's keypair in `this-device.json` when the
    /// host is a device. `Ok(false)` when either does not open; an `Err` is a
    /// file that cannot be read or parsed. Costs one Argon2id derivation.
    pub fn passphrase_opens_store(&self, passphrase: &str) -> Result<bool> {
        let wrapped = self.read_wrapped()?;
        let ruk = PassphraseBackend::from_wrapped(&wrapped, passphrase).root_unlock_key()?;
        match unwrap_umk_with_ruk(&ruk, &wrapped.wrapped_umk) {
            Ok(_) => {}
            Err(VaultError::Crypto(_)) => return Ok(false),
            Err(error) => return Err(error),
        }
        if !self.is_device() {
            return Ok(true);
        }
        match self.read_this_device()?.unlock(&ruk) {
            Ok(_) => Ok(true),
            Err(VaultError::Crypto(_) | VaultError::Malformed(_)) => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// The new contents of the files the passphrase wraps on this store,
    /// re-wrapped from `current` to `new`, for
    /// [`crate::passphrase_change::ChangeLock::commit`]: `vault/umk.json`
    /// (fresh Argon2id salt; Secret Key, cost and UMK kept) and, on a device,
    /// `vault/this-device.json` (CRED-AREQ12, `specs/Credential-Automation.md`
    /// § Changing the passphrase). Nothing is written. A `current` that does
    /// not open them is an error ([`VaultError::Crypto`] for `umk.json`).
    pub fn passphrase_change_items(
        &self,
        current: &str,
        new: &str,
    ) -> Result<Vec<crate::passphrase_change::StagedItem>> {
        use crate::passphrase_change::StagedItem;
        use zeroize::Zeroizing;

        let wrapped = self.read_wrapped()?;
        let (rewrapped, current_ruk, new_ruk) = wrapped.with_new_passphrase(current, new)?;
        let mut items = vec![StagedItem {
            path: self.paths.umk_file(),
            contents: Zeroizing::new(serde_json::to_vec_pretty(&rewrapped)?),
        }];
        if self.is_device() {
            let this_device =
                self.read_this_device()?.with_new_root_unlock_key(&current_ruk, &new_ruk)?;
            items.push(StagedItem {
                path: self.paths.this_device_file(),
                contents: Zeroizing::new(serde_json::to_vec_pretty(&this_device)?),
            });
        }
        Ok(items)
    }

    /// Whether any file of this host's vault membership
    /// ([`VaultPaths::device_membership_files`]) is present, counting a
    /// symlink (even a dangling one) as present.
    pub fn has_membership_files(&self) -> bool {
        self.paths
            .device_membership_files()
            .iter()
            .any(|path| fs::symlink_metadata(path).is_ok())
    }

    /// Move the files of this host's vault membership
    /// ([`VaultPaths::device_membership_files`]) into a new, uniquely named
    /// `vault/displaced/<stamp>/` directory, and return it (`None` when none
    /// is present). Each file is moved with one `rename` within the vault
    /// directory, so a symlink moves as the link (its target is untouched)
    /// and nothing is copied or deleted. When one rename fails the ones
    /// already made are undone and the error is returned, so the host is
    /// left as it was.
    ///
    /// Refused, with nothing changed, when there is something to move and the
    /// vault directory itself is a symlink: every rename and every write of the join would then happen
    /// in the link's target (a shared mount), which is the copy a join must
    /// never write through ([`Self::vault_dir_is_symlink`]).
    pub fn move_membership_aside(&self) -> Result<Option<std::path::PathBuf>> {
        let present: Vec<std::path::PathBuf> = self
            .paths
            .device_membership_files()
            .into_iter()
            .filter(|path| fs::symlink_metadata(path).is_ok())
            .collect();
        if present.is_empty() {
            return Ok(None);
        }
        if self.vault_dir_is_symlink() {
            return Err(VaultError::Malformed(
                "the vault directory is a symlink; a join does not move or write files in its \
                 target. Deploy `umk.json` alone, or replace the link with a directory",
            ));
        }
        let dir = self.new_displaced_dir()?;
        let mut moved: Vec<(std::path::PathBuf, std::path::PathBuf)> = Vec::new();
        for from in present {
            let Some(name) = from.file_name() else {
                continue;
            };
            let to = dir.join(name);
            if let Err(error) = fs::rename(&from, &to) {
                for (back_from, back_to) in moved.iter().rev() {
                    let _ = fs::rename(back_to, back_from);
                }
                let _ = fs::remove_dir(&dir);
                return Err(VaultError::io(&from, error));
            }
            moved.push((from, to));
        }
        Ok(Some(dir))
    }

    /// Whether the vault directory (`vault/`) is itself a symbolic link.
    pub fn vault_dir_is_symlink(&self) -> bool {
        fs::symlink_metadata(self.paths.vault_dir()).is_ok_and(|meta| meta.file_type().is_symlink())
    }

    /// Whether `vault/umk.json` is a **dangling** symbolic link: the entry is
    /// a link and following it finds nothing (`NotFound`). That is the key file
    /// of a held vault whose deployment stopped deploying it (a secrets
    /// manager's link into a mount that no longer carries the file): the vault
    /// key is gone, while the rest of the vault may still be on the host.
    ///
    /// Precisely that, and nothing that merely fails to read: a regular file
    /// that cannot be read or parsed, a link whose target exists but cannot be
    /// read, a link loop (`ELOOP`) and a target behind a directory this user
    /// may not search (`EACCES`) are all `false`, so that reading the key
    /// reports them as errors ([`Self::vault_fingerprint`]).
    pub fn umk_is_dangling_symlink(&self) -> bool {
        let umk = self.paths.umk_file();
        fs::symlink_metadata(&umk).is_ok_and(|meta| meta.file_type().is_symlink())
            && fs::metadata(&umk).is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
    }

    /// The invited devices of the roster this host holds
    /// (`vault/devices.json`, [`DeviceRoster::invited_device_keys`]): what is
    /// left on disk of **which vault** a host held once its `umk.json` is gone
    /// ([`Self::umk_is_dangling_symlink`]), checkable against a grant without
    /// unlocking anything ([`InvitedDeviceKeys`]). Empty when there is no
    /// roster, or when it lists only a self-enrolled first device. A roster
    /// that exists but cannot be read or parsed is an error, not an empty
    /// list: it is not evidence either way.
    pub fn held_vault_signed_devices(&self) -> Result<Vec<InvitedDeviceKeys>> {
        let path = self.paths.devices_file();
        match fs::symlink_metadata(&path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(VaultError::io(&path, error)),
            Ok(_) => {}
        }
        // Present (possibly a link): read through it, so that a dangling or
        // unreadable roster is an error rather than "no roster".
        let bytes = fs::read(&path).map_err(|e| VaultError::io(&path, e))?;
        let roster: DeviceRoster = serde_json::from_slice(&bytes)?;
        Ok(roster.invited_device_keys())
    }

    /// Put the files [`Self::move_membership_aside`] moved into `dir` back,
    /// replacing whatever a failed join wrote in their place. Best effort: it
    /// runs on an error path that is already being reported.
    fn restore_displaced(&self, dir: &Path) {
        for original in self.paths.device_membership_files() {
            let Some(name) = original.file_name() else {
                continue;
            };
            let moved = dir.join(name);
            if fs::symlink_metadata(&moved).is_err() {
                // Not moved: anything at the original path is what the failed
                // join wrote, and there was nothing there before it.
                if fs::symlink_metadata(&original).is_ok_and(|meta| meta.is_file()) {
                    let _ = fs::remove_file(&original);
                }
                continue;
            }
            let _ = fs::rename(&moved, &original);
        }
        let _ = fs::remove_dir(dir);
    }

    /// Create a new, owner-only directory under `vault/displaced/`, named by
    /// the current UTC time (`20261120T101500Z`), with a `-<n>` suffix when
    /// that name is taken. `create_dir` fails on an existing name, so two
    /// moves never share a directory.
    fn new_displaced_dir(&self) -> Result<std::path::PathBuf> {
        let parent = self.paths.displaced_dir();
        create_dir_private(&parent)?;
        let stamp = displaced_stamp(std::time::SystemTime::now());
        for attempt in 0u32..1000 {
            let name = if attempt == 0 {
                stamp.clone()
            } else {
                format!("{stamp}-{attempt}")
            };
            let dir = parent.join(name);
            match fs::create_dir(&dir) {
                Ok(()) => {
                    create_dir_private(&dir)?;
                    return Ok(dir);
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(VaultError::io(&dir, error)),
            }
        }
        Err(VaultError::io(
            &parent,
            std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "no free name for a displaced vault directory",
            ),
        ))
    }

    /// Seal `plaintext` for one enrolled device without storing it anywhere:
    /// the **projection envelope** a launching device hands a remote executor
    /// (Self-Hosted-Fleet G-projection, `specs/Self-Hosted-Fleet.md` § 3.6).
    ///
    /// The same two layers as [`seal_handover`](Self::seal_handover): the
    /// plaintext is sealed under the UMK, and that is sealed again under a
    /// fresh DEK wrapped only to `target_device`'s X25519 key, so the relay
    /// (which knows the target's public key) cannot plant a projection, and
    /// no other device can open one. `context` (an opaque non-secret string,
    /// the session or launch id) is bound as the envelope's object id, so an
    /// envelope cannot be replayed for a different launch.
    pub fn seal_projection(
        &mut self,
        target_device: &str,
        context: &str,
        plaintext: &[u8],
    ) -> Result<Vec<u8>> {
        let roster = self.read_devices()?;
        let target = roster
            .get(target_device)
            .ok_or_else(|| VaultError::DeviceNotFound(target_device.to_string()))?;
        let recipient = RecipientPublicKey::from_bytes(target.x25519_public);
        let id = projection_object_id(context);
        let umk = self.umk_for_sealing()?;
        let inner = SealedObject::seal(id.clone(), &umk, plaintext)?;
        let inner_bytes = serde_json::to_vec(&inner)?;
        let dek = ah_vault_crypto::envelope::generate_dek();
        let outer = SealedObject {
            version: inner.version,
            id,
            wrapped_dek: wrap_to_recipient(&recipient, &dek)?,
            sealed_secret: ah_vault_crypto::envelope::seal_secret(&dek, &inner_bytes)?,
        };
        Ok(serde_json::to_vec(&outer)?)
    }

    /// Open a [`seal_projection`](Self::seal_projection) envelope addressed to
    /// THIS device for `context`. Needs the session unlocked with the
    /// passphrase, because the device private key is sealed at rest under the
    /// passphrase-derived Root Unlock Key (as for
    /// [`open_handover`](Self::open_handover)). An envelope for another device
    /// or another `context`, or one a holder of the UMK did not write, fails.
    pub fn open_projection(&mut self, context: &str, envelope: &[u8]) -> Result<Vec<u8>> {
        let id = projection_object_id(context);
        let outer: SealedObject = serde_json::from_slice(envelope)?;
        if outer.id != id {
            return Err(VaultError::Malformed(
                "the projection envelope is for another launch",
            ));
        }
        let passphrase = self.session_passphrase()?;
        let wrapped = self.read_wrapped()?;
        let ruk = PassphraseBackend::from_wrapped(&wrapped, &passphrase).root_unlock_key()?;
        let keypair = self.read_this_device()?.unlock(&ruk)?;
        let dek =
            ah_vault_crypto::wrap::unwrap_with_recipient(&keypair.x25519, &outer.wrapped_dek)?;
        let inner_bytes = ah_vault_crypto::envelope::open_secret(&dek, &outer.sealed_secret)?;
        let inner: SealedObject = serde_json::from_slice(&inner_bytes)?;
        if inner.id != id {
            return Err(VaultError::Malformed(
                "the projection envelope names another launch inside",
            ));
        }
        let umk = self.unlocked()?.umk.clone();
        inner.open(&umk)
    }

    /// Revoke a device by id and **rotate the UMK** (design §"Device
    /// revocation"): drop the device's roster entry, generate a fresh UMK,
    /// re-wrap every per-secret DEK from the old UMK to the new one, re-wrap the
    /// identity private keys + the passphrase path under the new UMK, and
    /// re-wrap the new UMK to the REMAINING devices only. The revoked device's
    /// old wrapped UMK can no longer open the rotated vault.
    ///
    /// Requires the passphrase to re-derive the Root Unlock Key for the
    /// passphrase-path re-wrap, and an unlocked session for the old UMK.
    pub fn revoke_device(&mut self, device_id: &str) -> Result<()> {
        let passphrase = self.session_passphrase()?;
        self.revoke_device_with_passphrase(device_id, &passphrase)
    }

    /// Revoke + rotate using an explicitly supplied passphrase (the headless /
    /// non-interactive path; the interactive [`revoke_device`](Self::revoke_device)
    /// reuses the passphrase captured at unlock time). See
    /// [`revoke_device_reporting`](Self::revoke_device_reporting).
    pub fn revoke_device_with_passphrase(
        &mut self,
        device_id: &str,
        passphrase: &str,
    ) -> Result<()> {
        self.revoke_device_reporting(device_id, passphrase).map(|_| ())
    }

    /// Revoke `device_id` and rotate the UMK, returning what was done.
    ///
    /// The new UMK is wrapped **only** to the remaining entries whose inviter
    /// signature verifies against the vault identity. This device's own
    /// entry is signed first when it is not (a first device enrolled before
    /// rosters were signed); every other entry that does not verify is
    /// dropped beside the revoked one and reported in
    /// [`Revocation::dropped_unverified`]. Such an entry may be a key a relay
    /// planted in the roster of an earlier grant: wrapping the new UMK to it
    /// would hand the relay the vault.
    ///
    /// `passphrase` must open this vault's `umk.json` to the UMK of the
    /// unlocked session (the new UMK is wrapped under it); anything else is
    /// refused before anything is written.
    pub fn revoke_device_reporting(
        &mut self,
        device_id: &str,
        passphrase: &str,
    ) -> Result<Revocation> {
        let mut roster = self.read_devices()?;
        if !roster.contains(device_id) {
            return Err(VaultError::DeviceNotFound(device_id.to_string()));
        }
        if roster.devices.len() <= 1 {
            return Err(VaultError::LastDevice);
        }
        let wrapped = self.read_wrapped()?;
        let own = self.own_device()?;
        // Old UMK and identity signer from the live session; RUK from the
        // unchanged passphrase path.
        let (old_umk, identity) = self.session_keys()?;
        let ruk = verified_root_unlock_key(&wrapped, passphrase, &old_umk)?;

        // Drop the revoked device, then everything the vault did not vouch for.
        roster.devices.retain(|d| d.id != device_id);
        roster.sign_own_entry(&identity, own.as_ref());
        let dropped_unverified = roster.retain_verified(&wrapped.ed25519_public);

        let roster = self.rotate_umk_for(
            roster,
            &wrapped,
            &ruk,
            &old_umk,
            &identity,
            &signer_id(own.as_ref()),
        )?;
        Ok(Revocation {
            revoked: device_id.to_string(),
            roster_version: roster.roster_version,
            umk_epoch: roster.umk_epoch,
            remaining: roster.devices.iter().map(|d| d.id.clone()).collect(),
            dropped_unverified,
        })
    }

    /// Rotate the UMK and hand the new one to `roster`, every entry of which
    /// the caller has verified: a fresh UMK; every per-secret DEK, the
    /// identity private keys and the passphrase path (`ruk`) re-wrapped under
    /// it; the new UMK wrapped to each entry's X25519 key; the epoch and the
    /// roster version advanced and the roster signed by `identity`. Persists
    /// all of it and the rotated session, and returns the roster written.
    fn rotate_umk_for(
        &mut self,
        mut roster: DeviceRoster,
        wrapped: &WrappedVault,
        ruk: &RootUnlockKey,
        old_umk: &SymmetricKey,
        identity: &ProvenanceSigner,
        signed_by: &str,
    ) -> Result<DeviceRoster> {
        // Rotate: fresh UMK, identity keys + passphrase path re-wrapped.
        let (new_wrapped, new_unlocked, new_umk) = wrapped.rotate_umk(ruk, old_umk)?;

        // Ready the roster for the new UMK before any object file changes:
        // every step here can refuse (an entry the vault did not sign, a
        // counter at its limit), and a refusal after the DEKs below were
        // re-wrapped would leave them under a UMK that is never persisted.
        // Re-wrap the new UMK to each (verified) device's X25519 public key.
        for dev in roster.devices.iter_mut() {
            let recipient = RecipientPublicKey::from_bytes(dev.x25519_public);
            dev.wrapped_umk = wrap_to_recipient(&recipient, &new_umk)?;
        }
        roster.umk_epoch = roster
            .umk_epoch
            .checked_add(1)
            .ok_or(VaultError::Malformed("UMK epoch overflow"))?;
        roster.advance_and_sign(identity, &wrapped.x25519_public, signed_by)?;

        // Re-wrap every per-secret DEK from the old UMK to the new UMK.
        self.rewrap_objects(old_umk, &new_umk, true)?;

        // Persist the rotated material.
        self.write_wrapped(&new_wrapped)?;
        self.write_devices(&roster)?;
        self.store_unlocked(new_unlocked)?;
        Ok(roster)
    }

    /// Rename an enrolled device (non-cryptographic metadata only).
    ///
    /// The name is covered by the roster signature, so a rename made while
    /// the session is unlocked is signed like any change. One made while
    /// locked (as `ah credentials device rename` does), or on a roster that
    /// lists an entry the vault never signed (which the vault does not sign
    /// over, [`Self::repair_device_roster`]), is written unsigned: the
    /// whole-roster signature is stale until the next signed change, which
    /// every path that sends the roster off this host makes first.
    pub fn rename_device(&mut self, device_id: &str, new_name: &str) -> Result<()> {
        let mut roster = self.read_devices()?;
        let dev = roster
            .get_mut(device_id)
            .ok_or_else(|| VaultError::DeviceNotFound(device_id.to_string()))?;
        dev.name = new_name.to_string();
        match self.session_keys() {
            Ok((_, identity)) => {
                let wrapped = self.read_wrapped()?;
                let own = self.own_device()?;
                let mut signed = roster.clone();
                signed.sign_own_entry(&identity, own.as_ref());
                match signed.advance_and_sign(
                    &identity,
                    &wrapped.x25519_public,
                    &signer_id(own.as_ref()),
                ) {
                    Ok(()) => roster = signed,
                    Err(VaultError::UnverifiedDevices(_)) => {}
                    Err(error) => return Err(error),
                }
            }
            Err(VaultError::Locked) => {}
            Err(error) => return Err(error),
        }
        self.write_devices(&roster)
    }

    /// Check this host's roster against the vault identity, changing nothing
    /// and unlocking nothing (only public keys are involved): each entry's
    /// standing, and the whole-roster signature. An entry reported
    /// [`Unverified`](crate::device::EntryStatus::Unverified) is one nothing
    /// proves the vault invited: compare its fingerprint with the real
    /// devices, and treat the UMK as compromised if it is a stranger's.
    pub fn audit_device_roster(&self) -> Result<RosterAudit> {
        let wrapped = self.read_wrapped()?;
        let roster = self.read_devices()?;
        let own = self.own_device()?;
        Ok(roster.audit(
            &wrapped.x25519_public,
            &wrapped.ed25519_public,
            own.as_ref(),
        ))
    }

    /// Repair a roster that holds entries the vault identity never signed
    /// (planted by a relay in a grant joined before joins checked every
    /// entry, or a first device of another host enrolled before rosters were
    /// signed), so that approvals work again and nothing unverified can ever
    /// receive the UMK.
    ///
    /// - This device's own unsigned entry is signed with the identity.
    /// - An unsigned entry whose fingerprint the operator compared with the
    ///   real device and passes in `vouched` is signed with the identity and
    ///   kept. Every vouched fingerprint must name an entry
    ///   ([`VaultError::DeviceNotFound`] otherwise, before anything changes).
    /// - Every other entry whose signature does not verify is **dropped**,
    ///   and the UMK is then **rotated** (as by a revocation) and wrapped to
    ///   the remaining entries only: a dropped entry may hold the current
    ///   UMK, if a revocation made before revocations checked signatures
    ///   wrapped it to its key. Rotation protects what is sealed afterwards
    ///   only; what that key could open before is disclosed.
    /// - With nothing dropped, the current UMK is wrapped afresh to every
    ///   entry (undoing any blob a relay swapped) and nothing is rotated.
    ///
    /// The roster is then signed at its next version. Needs an unlocked
    /// session and the passphrase that opens this vault's `umk.json` to the
    /// session's UMK.
    pub fn repair_device_roster(
        &mut self,
        passphrase: &str,
        vouched: &[Fingerprint],
    ) -> Result<RosterRepair> {
        let mut roster = self.read_devices()?;
        let wrapped = self.read_wrapped()?;
        let own = self.own_device()?;
        let (old_umk, identity) = self.session_keys()?;
        let ruk = verified_root_unlock_key(&wrapped, passphrase, &old_umk)?;
        if let Some(missing) = vouched.iter().find(|fingerprint| {
            !roster.devices.iter().any(|d| d.fingerprint().matches(fingerprint))
        }) {
            return Err(VaultError::DeviceNotFound(missing.short.clone()));
        }

        let mut signed = Vec::new();
        if roster.sign_own_entry(&identity, own.as_ref()) {
            signed.extend(own.as_ref().map(|own| own.id.clone()));
        }
        for device in roster.devices.iter_mut() {
            if device.verify_inviter(&wrapped.ed25519_public).is_err()
                && vouched.iter().any(|fingerprint| device.fingerprint().matches(fingerprint))
            {
                // Before rosters were signed only the first device went
                // unsigned; one the operator vouches for is that device.
                if device.inviter_signature.is_empty() {
                    device.self_enrolled = true;
                }
                device.inviter_signature =
                    sign_device_invite(&identity, &device.x25519_public, &device.ed25519_public)
                        .to_vec();
                signed.push(device.id.clone());
            }
        }
        let dropped = roster.retain_verified(&wrapped.ed25519_public);

        let signed_by = signer_id(own.as_ref());
        let (roster, rotated) = if dropped.is_empty() {
            for device in roster.devices.iter_mut() {
                let recipient = RecipientPublicKey::from_bytes(device.x25519_public);
                device.wrapped_umk = wrap_to_recipient(&recipient, &old_umk)?;
            }
            roster.advance_and_sign(&identity, &wrapped.x25519_public, &signed_by)?;
            self.write_devices(&roster)?;
            (roster, false)
        } else {
            let roster =
                self.rotate_umk_for(roster, &wrapped, &ruk, &old_umk, &identity, &signed_by)?;
            (roster, true)
        };
        Ok(RosterRepair {
            roster_version: roster.roster_version,
            umk_epoch: roster.umk_epoch,
            signed,
            dropped,
            rotated,
        })
    }

    /// Refuse a roster from outside (`offered`, already verified for the
    /// vault whose identity keys are given) that is older than the signed
    /// roster of the same vault this host holds: a lower version is a
    /// rollback ([`VaultError::RosterRollback`]), and the same version with
    /// other contents is a change made from an older base by a device that
    /// had not seen the one this host holds ([`VaultError::RosterRefused`]).
    /// Either may list a device revoked since.
    ///
    /// The held roster counts only when it is this vault's (an entry of it
    /// carries this identity's signature) and was signed (version above 0).
    /// One that cannot be read or parsed is no evidence either way: the join
    /// replaces or moves it aside as it did before rosters were versioned.
    fn refuse_older_roster(
        &self,
        offered: &DeviceRoster,
        identity_x25519_public: &[u8; 32],
        identity_ed25519_public: &[u8; 32],
    ) -> Result<()> {
        let Ok(held) = self.read_devices() else {
            return Ok(());
        };
        let of_this_vault = held
            .devices
            .iter()
            .any(|device| device.verify_inviter(identity_ed25519_public).is_ok());
        if !of_this_vault || held.roster_version == 0 {
            return Ok(());
        }
        if offered.roster_version < held.roster_version {
            return Err(VaultError::RosterRollback {
                held: held.roster_version,
                offered: offered.roster_version,
            });
        }
        if offered.roster_version == held.roster_version
            && !offered.same_contents(&held, identity_x25519_public, identity_ed25519_public)
        {
            return Err(VaultError::RosterRefused(format!(
                "another roster at version {} than the one this host holds",
                held.roster_version
            )));
        }
        // A later version does not make a roster a successor: a device that
        // missed a revocation goes on advancing its own version at the old
        // UMK epoch. Its roster wraps the old UMK to everyone and may still
        // list the revoked device, so taking it would undo the rotation.
        if offered.umk_epoch < held.umk_epoch {
            return Err(VaultError::RosterRefused(format!(
                "UMK epoch {} is older than epoch {} this host holds",
                offered.umk_epoch, held.umk_epoch
            )));
        }
        Ok(())
    }

    /// Check a roster of this vault synced from another device (`offered`,
    /// fetched from the relay) without unlocking anything, so a daemon can
    /// run it on every sync pass. Nothing changes but the record of the
    /// newest roster seen (`vault/seen-roster.json`).
    ///
    /// `offered` must verify as a joining device's roster does
    /// ([`DeviceRoster::verify`]: every entry, and the whole roster, signed by
    /// the vault identity) and must not be older than the roster this host
    /// holds or the newest it has seen ([`VaultError::RosterRollback`]; the
    /// same version with other contents is [`VaultError::RosterRefused`]). A
    /// later roster is recorded. While the recorded roster carries a later UMK
    /// epoch than the held one, sealing is refused with
    /// [`VaultError::StaleUmkEpoch`] until [`Self::adopt_device_roster`]
    /// moves this host to its UMK.
    pub fn observe_device_roster(&mut self, offered: &DeviceRoster) -> Result<RosterObservation> {
        let wrapped = self.read_wrapped()?;
        let (identity_x25519, identity_ed25519) = (wrapped.x25519_public, wrapped.ed25519_public);
        offered.verify(&identity_x25519, &identity_ed25519)?;
        self.refuse_older_roster(offered, &identity_x25519, &identity_ed25519)?;
        let held = self.read_devices()?;
        if offered.roster_version <= held.roster_version {
            if offered.same_contents(&held, &identity_x25519, &identity_ed25519) {
                return Ok(RosterObservation::Current);
            }
            return Err(VaultError::RosterRollback {
                held: held.roster_version,
                offered: offered.roster_version,
            });
        }
        if let Some(seen) = self.read_seen_roster()? {
            if offered.roster_version < seen.roster_version {
                return Err(VaultError::RosterRollback {
                    held: seen.roster_version,
                    offered: offered.roster_version,
                });
            }
            if offered.roster_version == seen.roster_version
                && !offered.same_contents(&seen, &identity_x25519, &identity_ed25519)
            {
                return Err(VaultError::RosterRefused(format!(
                    "another roster at version {} than the one this host has seen",
                    seen.roster_version
                )));
            }
        }
        self.ensure_vault_dir()?;
        write_private(
            &self.paths.seen_roster_file(),
            &serde_json::to_vec_pretty(offered)?,
        )?;
        let own = self.own_device()?;
        Ok(RosterObservation::Newer {
            roster_version: offered.roster_version,
            umk_epoch: offered.umk_epoch,
            umk_rotated: offered.umk_epoch > held.umk_epoch,
            lists_this_device: own.as_ref().is_some_and(|own| own_entry(offered, own).is_some()),
        })
    }

    /// Adopt the newest roster [observed](Self::observe_device_roster): when
    /// it carries a UMK another device rotated to, unwrap it from this
    /// device's own entry with the device key, and re-wrap the identity keys,
    /// the passphrase path and every local object that opens under the old
    /// UMK under it; then hold the roster. With nothing observed, or nothing
    /// newer than the held roster, nothing changes.
    ///
    /// A roster that no longer lists this device fails with
    /// [`VaultError::DeviceRevoked`] (and sealing stays refused). Needs an
    /// unlocked session and the passphrase that opens this vault's `umk.json`
    /// to its UMK. Other unlock paths (`unlock.json`, the Emergency Kit
    /// wrapping) still wrap the old UMK afterwards, as after a revocation.
    pub fn adopt_device_roster(&mut self, passphrase: &str) -> Result<RosterAdoption> {
        let wrapped = self.read_wrapped()?;
        let (identity_x25519, identity_ed25519) = (wrapped.x25519_public, wrapped.ed25519_public);
        let held = self.read_devices()?;
        let unchanged = RosterAdoption {
            roster_version: held.roster_version,
            umk_epoch: held.umk_epoch,
            umk_rotated: false,
            rewrapped_objects: 0,
        };
        let seen_path = self.paths.seen_roster_file();
        let Some(seen) = self.read_seen_roster()? else {
            return Ok(unchanged);
        };
        if seen.roster_version <= held.roster_version {
            fs::remove_file(&seen_path).map_err(|e| VaultError::io(&seen_path, e))?;
            return Ok(unchanged);
        }
        // Recorded by `observe_device_roster`, but it came from the relay:
        // checked again before anything is unwrapped from it.
        seen.verify(&identity_x25519, &identity_ed25519)?;
        self.refuse_older_roster(&seen, &identity_x25519, &identity_ed25519)?;

        let (old_umk, _identity) = self.session_keys()?;
        let ruk = verified_root_unlock_key(&wrapped, passphrase, &old_umk)?;
        let own = self.read_this_device()?;
        let Some(entry) = own_entry(&seen, &own) else {
            return Err(VaultError::DeviceRevoked);
        };
        let device_keys = own.unlock(&ruk)?;
        let new_umk =
            ah_vault_crypto::wrap::unwrap_with_recipient(&device_keys.x25519, &entry.wrapped_umk)?;
        let umk_rotated = new_umk.as_bytes() != old_umk.as_bytes();
        let mut rewrapped_objects = 0;
        if umk_rotated {
            let (new_wrapped, new_unlocked) = wrapped.rewrap_to_umk(&ruk, &old_umk, &new_umk)?;
            rewrapped_objects = self.rewrap_objects(&old_umk, &new_umk, false)?;
            self.write_wrapped(&new_wrapped)?;
            self.write_devices(&seen)?;
            self.store_unlocked(new_unlocked)?;
        } else {
            self.write_devices(&seen)?;
        }
        fs::remove_file(&seen_path).map_err(|e| VaultError::io(&seen_path, e))?;
        Ok(RosterAdoption {
            roster_version: seen.roster_version,
            umk_epoch: seen.umk_epoch,
            umk_rotated,
            rewrapped_objects,
        })
    }

    /// This device's signed acknowledgement that it holds the roster (and
    /// UMK epoch) it holds now, for the device that rotated the UMK
    /// ([`Self::device_rotation_status`]). Signed with this device's own
    /// Ed25519 key, so it needs the passphrase that opens `this-device.json`.
    pub fn acknowledge_device_roster(&self, passphrase: &str) -> Result<RosterAck> {
        let wrapped = self.read_wrapped()?;
        let roster = self.read_devices()?;
        let own = self.read_this_device()?;
        let Some(entry) = own_entry(&roster, &own) else {
            return Err(VaultError::DeviceRevoked);
        };
        let ruk = PassphraseBackend::from_wrapped(&wrapped, passphrase).root_unlock_key()?;
        let device_keys = own.unlock(&ruk)?;
        Ok(RosterAck::sign(
            &device_keys.ed25519,
            entry,
            &roster,
            &wrapped.ed25519_public,
        ))
    }

    /// Which devices of the held roster hold its UMK epoch, given the
    /// acknowledgements collected from them: the rotation is pending on
    /// every device in [`RotationStatus::pending`]. Unlocks nothing.
    pub fn device_rotation_status(&self, acks: &[RosterAck]) -> Result<RotationStatus> {
        let wrapped = self.read_wrapped()?;
        Ok(self.read_devices()?.rotation_status(&wrapped.ed25519_public, acks))
    }

    /// The newest roster observed and not adopted yet, if any.
    fn read_seen_roster(&self) -> Result<Option<DeviceRoster>> {
        let path = self.paths.seen_roster_file();
        if !path.is_file() {
            return Ok(None);
        }
        let bytes = fs::read(&path).map_err(|e| VaultError::io(&path, e))?;
        Ok(Some(serde_json::from_slice(&bytes)?))
    }

    /// The unlocked session's UMK, to seal a new object under; refused with
    /// [`VaultError::StaleUmkEpoch`] while an observed roster carries a later
    /// UMK epoch than the held one (another device revoked a device and
    /// rotated the UMK; this host has not adopted it).
    fn umk_for_sealing(&mut self) -> Result<SymmetricKey> {
        let umk = self.unlocked()?.umk.clone();
        if let Some(seen) = self.read_seen_roster()? {
            let held = self.read_devices()?;
            if seen.umk_epoch > held.umk_epoch {
                return Err(VaultError::StaleUmkEpoch {
                    held: held.umk_epoch,
                    seen: seen.umk_epoch,
                });
            }
        }
        Ok(umk)
    }

    /// This host's own device record (`this-device.json`) when it is a
    /// device of its vault, `None` when it is not.
    fn own_device(&self) -> Result<Option<ThisDevice>> {
        if !self.is_device() {
            return Ok(None);
        }
        self.read_this_device().map(Some)
    }

    /// Copies of the unlocked session's UMK and identity signer (both
    /// zeroized on drop), or [`VaultError::Locked`].
    fn session_keys(&mut self) -> Result<(SymmetricKey, ProvenanceSigner)> {
        let unlocked = self.unlocked()?;
        Ok((unlocked.umk.clone(), unlocked.ed25519.clone_signer()))
    }

    /// Read the device roster, or a default empty roster if none exists.
    pub fn read_devices(&self) -> Result<DeviceRoster> {
        let path = self.paths.devices_file();
        if !path.is_file() {
            return Ok(DeviceRoster::default());
        }
        let bytes = fs::read(&path).map_err(|e| VaultError::io(&path, e))?;
        Ok(serde_json::from_slice(&bytes)?)
    }

    /// Whether this host is an enrolled device of its vault: it has its own
    /// device record (`vault/this-device.json`). A host holding only a copy of
    /// another device's `umk.json` is initialized but not a device.
    pub fn is_device(&self) -> bool {
        self.paths.this_device_file().is_file()
    }

    /// The vault identity fingerprint (of the identity public keys in
    /// `umk.json`): what `ah credentials device list` shows and a joining
    /// device pins.
    pub fn vault_fingerprint(&self) -> Result<Fingerprint> {
        let wrapped = self.read_wrapped()?;
        Ok(Fingerprint::from_public_keys(
            &wrapped.x25519_public,
            &wrapped.ed25519_public,
        ))
    }

    /// Read this host's own device record (`vault/this-device.json`).
    pub fn read_this_device(&self) -> Result<ThisDevice> {
        self.recover_interrupted_passphrase_change()?;
        let path = self.paths.this_device_file();
        if !path.is_file() {
            return Err(VaultError::NotADevice);
        }
        let bytes = fs::read(&path).map_err(|e| VaultError::io(&path, e))?;
        Ok(serde_json::from_slice(&bytes)?)
    }

    /// Test-only: expose the live UMK bytes so device tests can assert that the
    /// upload payload contains only ciphertext (never the plaintext UMK) and
    /// that per-device unwrapping yields the exact UMK.
    #[cfg(test)]
    pub(crate) fn debug_umk_bytes(&mut self) -> Result<Vec<u8>> {
        let unlocked = self.unlocked()?;
        Ok(unlocked.umk.as_bytes().to_vec())
    }

    /// Re-wrap every sealed object's DEK from `old_umk` to `new_umk`. The sealed
    /// secret ciphertext is untouched (only the DEK wrapping changes); object
    /// versions/epochs are bumped to reflect the rotation.
    ///
    /// `rotation` is a UMK rotation made on this host: every UMK object must
    /// open under `old_umk`, and each one re-wrapped is a new version of it.
    /// Otherwise this host adopts a UMK another device rotated to
    /// ([`Self::adopt_device_roster`]): objects that already open under
    /// `new_umk` (pulled after that device re-wrapped them) and objects that
    /// open under neither are left as they are, and versions are not bumped
    /// (the rotating device publishes the new versions). Returns how many
    /// objects were re-wrapped.
    fn rewrap_objects(
        &mut self,
        old_umk: &SymmetricKey,
        new_umk: &SymmetricKey,
        rotation: bool,
    ) -> Result<usize> {
        let objects_dir = self.paths.objects_dir();
        if !objects_dir.is_dir() {
            return Ok(0);
        }
        let mut rewrapped = 0;
        let _ledger = self.lock_ledger()?;
        let mut state = self.read_sync_state()?;
        let entries = fs::read_dir(&objects_dir).map_err(|e| VaultError::io(&objects_dir, e))?;
        for entry in entries {
            let entry = entry.map_err(|e| VaultError::io(&objects_dir, e))?;
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let bytes = fs::read(&path).map_err(|e| VaultError::io(&path, e))?;
            let mut object: SealedObject = serde_json::from_slice(&bytes)?;
            // A pending handover object's DEK is wrapped to one device's key,
            // not to the UMK, so there is nothing to re-wrap: its inner layer
            // stays under the old UMK, and the sending device seals it again
            // if the target cannot open it. (A handover id that was replaced
            // by a tombstone is an ordinary UMK object and is re-wrapped.)
            if object.id.starts_with(crate::object::HANDOVER_PREFIX)
                && unwrap_dek(old_umk, &object.wrapped_dek).is_err()
            {
                continue;
            }
            if !rotation
                && (unwrap_dek(new_umk, &object.wrapped_dek).is_ok()
                    || unwrap_dek(old_umk, &object.wrapped_dek).is_err())
            {
                continue;
            }
            // Unwrap the DEK under the old UMK, re-wrap it under the new UMK.
            let dek = unwrap_dek(old_umk, &object.wrapped_dek)?;
            object.wrapped_dek = wrap_dek(new_umk, &dek)?;
            self.write_object(&object)?;
            rewrapped += 1;
            // Bump the object's epoch (new UMK generation) and version.
            if let Some(os) = state.objects.get_mut(&object.id).filter(|_| rotation) {
                os.epoch += 1;
                os.version += 1;
            }
        }
        self.write_sync_state(&state)?;
        Ok(rewrapped)
    }

    /// Build a [`DeviceRecord`] wrapping `umk` to a generated device's pubkey.
    fn build_device_record(
        &self,
        gen: &GeneratedDevice,
        umk: &SymmetricKey,
        name: &str,
        inviter_signature: Vec<u8>,
    ) -> Result<DeviceRecord> {
        let recipient = RecipientPublicKey::from_bytes(gen.x25519_public());
        let wrapped_umk = wrap_to_recipient(&recipient, umk)?;
        Ok(DeviceRecord {
            id: gen.id.clone(),
            name: name.to_string(),
            x25519_public: gen.x25519_public(),
            ed25519_public: gen.ed25519_public(),
            wrapped_umk,
            inviter_signature,
            self_enrolled: false,
        })
    }

    /// The passphrase captured at unlock/create time, for the rotation re-wrap.
    /// `None` (→ [`VaultError::Locked`]) when no passphrase-based session exists.
    fn session_passphrase(&self) -> Result<String> {
        self.session_passphrase.clone().ok_or(VaultError::Locked)
    }

    /// Seal a registry credential (`keys/{account}/{agent}.json` payload bytes)
    /// into a vault object under `vault/objects/`, recording its version/epoch in
    /// the sync-state ledger. Requires an unlocked session. Returns the object id.
    ///
    /// `plaintext` is the exact bytes of the registry payload; sealing is
    /// byte-preserving (the round-trip yields identical bytes).
    pub fn seal_registry_credential(
        &mut self,
        account: &str,
        agent: &str,
        plaintext: &[u8],
    ) -> Result<String> {
        self.seal_personal_object(object_id(account, agent), plaintext)
    }

    /// Seal `plaintext` as a personal object under the explicit id `id` (UMK
    /// wrapping, as [`seal_registry_credential`](Self::seal_registry_credential)).
    /// Used to replace a handover object with a tombstone under its own id.
    pub fn seal_personal_with_id(&mut self, id: &str, plaintext: &[u8]) -> Result<String> {
        validate_object_id(id)?;
        self.seal_personal_object(id.to_string(), plaintext)
    }

    /// Seal `plaintext` (a registry credential envelope) as a **handover
    /// object** addressed to the enrolled device `target_device`
    /// (`specs/Remote-LLM-Proxy-Held-Login-Custody.md` § How a login reaches the proxy host),
    /// persist it under [`handover_object_id`](crate::object::handover_object_id)
    /// and record it in the sync ledger. Returns the object id.
    ///
    /// Two layers, with no new primitive: the plaintext is first sealed under
    /// the UMK exactly like a registry object, and that sealed object is
    /// sealed again under a fresh DEK wrapped only to the target device's
    /// X25519 public key from the roster ([`wrap_to_recipient`], the wrapping
    /// enrollment uses for the UMK). Opening needs both the target device's
    /// private key and the UMK, so no other enrolled device can open it, and
    /// only a holder of the UMK can have written it (the relay knows the
    /// target's public key, so the outer layer alone would let it plant one).
    ///
    /// On the wire it is an ordinary personal object; its id is what tells
    /// it apart. Requires an unlocked session.
    pub fn seal_handover(
        &mut self,
        target_device: &str,
        account: &str,
        agent: &str,
        plaintext: &[u8],
    ) -> Result<String> {
        let roster = self.read_devices()?;
        let target = roster
            .get(target_device)
            .ok_or_else(|| VaultError::DeviceNotFound(target_device.to_string()))?;
        let recipient = RecipientPublicKey::from_bytes(target.x25519_public);
        let id = crate::object::handover_object_id(target_device, account, agent);
        let umk = self.umk_for_sealing()?;
        let inner = SealedObject::seal(id.clone(), &umk, plaintext)?;
        let inner_bytes = serde_json::to_vec(&inner)?;
        let dek = ah_vault_crypto::envelope::generate_dek();
        let outer = SealedObject {
            version: inner.version,
            id: id.clone(),
            wrapped_dek: wrap_to_recipient(&recipient, &dek)?,
            sealed_secret: ah_vault_crypto::envelope::seal_secret(&dek, &inner_bytes)?,
        };
        self.ensure_objects_dir()?;
        self.write_object(&outer)?;
        let _ledger = self.lock_ledger()?;
        let mut state = self.read_sync_state()?;
        state.record_write(&id);
        self.write_sync_state(&state)?;
        Ok(id)
    }

    /// Open the handover object `object_id` addressed to this device (see
    /// [`seal_handover`](Self::seal_handover)), returning the plaintext.
    ///
    /// The device's X25519 private key is wrapped at rest under the
    /// passphrase-derived Root Unlock Key (`vault/this-device.json`), so this
    /// needs a session unlocked with the passphrase; a session unlocked
    /// another way is [`VaultError::Locked`]. A handover addressed to another
    /// device, or not written by a holder of this vault's UMK, fails with a
    /// crypto error.
    pub fn open_handover(&mut self, object_id: &str) -> Result<Vec<u8>> {
        let Some(outer) = self.read_sealed_object(object_id)? else {
            return Err(VaultError::ObjectNotFound(object_id.to_string()));
        };
        let passphrase = self.session_passphrase()?;
        let wrapped = self.read_wrapped()?;
        let ruk = PassphraseBackend::from_wrapped(&wrapped, &passphrase).root_unlock_key()?;
        let keypair = self.read_this_device()?.unlock(&ruk)?;
        let dek =
            ah_vault_crypto::wrap::unwrap_with_recipient(&keypair.x25519, &outer.wrapped_dek)?;
        let inner_bytes = ah_vault_crypto::envelope::open_secret(&dek, &outer.sealed_secret)?;
        let inner: SealedObject = serde_json::from_slice(&inner_bytes)?;
        if inner.id != object_id {
            return Err(VaultError::Malformed(
                "handover object names another object id inside",
            ));
        }
        let umk = {
            let unlocked = self.unlocked()?;
            unlocked.umk.clone()
        };
        inner.open(&umk)
    }

    /// Seal a **named service credential** (a secret beyond the agent logins —
    /// the Figma PAT/OAuth is the first, Extras §"Credential Integration") into a
    /// vault object under `vault/objects/`, keyed by its `(name, service)` id
    /// ([`svc_object_id`]). Requires an unlocked session. Returns the object id.
    ///
    /// This is the personal (single-user) analogue of a shared service secret;
    /// it reuses the exact same sealing path as an agent-login credential
    /// ([`seal_registry_credential`](Self::seal_registry_credential)) — a fresh
    /// per-secret DEK under the existing envelope, **no new crypto** — so a
    /// `figma-pat` stores, retrieves, syncs, and rotates like any credential.
    /// `plaintext` sealing is byte-preserving (the round-trip yields identical
    /// bytes); re-sealing rotates the secret and bumps its sync-state version.
    pub fn seal_service_credential(
        &mut self,
        name: &str,
        service: &str,
        plaintext: &[u8],
    ) -> Result<String> {
        self.seal_personal_object(svc_object_id(name, service), plaintext)
    }

    /// Retrieve a previously sealed **named service credential** back to its
    /// decrypted plaintext bytes, for the launch-time injector only (the
    /// resolved secret is materialized into the sandbox as the Extra declares —
    /// env / keychain / config file — and never written to the repo). Requires
    /// an unlocked session; a wrong UMK / tamper yields a crypto error. Thin
    /// wrapper over [`open_object`](Self::open_object) keyed by
    /// [`svc_object_id`].
    pub fn open_service_credential(&mut self, name: &str, service: &str) -> Result<Vec<u8>> {
        self.open_object(&svc_object_id(name, service))
    }

    /// Delete a previously sealed **named service credential**: remove its
    /// on-disk `vault/objects/<id>.json` and drop its sync-state entry. Returns
    /// `true` if an object file was removed. The vault's UMK and every other
    /// object are untouched; this does not require an unlocked session (the
    /// object is opaque ciphertext being deleted, not decrypted).
    pub fn remove_service_credential(&mut self, name: &str, service: &str) -> Result<bool> {
        let object_id = svc_object_id(name, service);
        let path = self.object_file_checked(&object_id)?;
        let existed = path.is_file();
        if existed {
            fs::remove_file(&path).map_err(|e| VaultError::io(&path, e))?;
        }
        let _ledger = self.lock_ledger()?;
        let mut state = self.read_sync_state()?;
        if state.objects.remove(&object_id).is_some() {
            self.write_sync_state(&state)?;
        }
        Ok(existed)
    }

    /// Seal a **session credential** (the secret one agent session was
    /// started with, e.g. a REST task's LLM API key) under
    /// [`session_credential_object_id`], with the same envelope as every
    /// personal object: a fresh per-secret DEK wrapped under the UMK, **no new
    /// crypto**. Unlike a registry or service credential it is **not recorded
    /// in the sync ledger**: it belongs to the device that runs the session,
    /// for the session's lifetime, so it is never pushed to the platform or
    /// another device. Re-sealing replaces it. Requires an unlocked session.
    pub fn seal_session_credential(
        &mut self,
        session_id: &str,
        plaintext: &[u8],
    ) -> Result<String> {
        let id = session_credential_object_id(session_id);
        validate_object_id(&id)?;
        let umk = self.umk_for_sealing()?;
        let object = SealedObject::seal(id.clone(), &umk, plaintext)?;
        self.ensure_objects_dir()?;
        self.write_object(&object)?;
        Ok(id)
    }

    /// Open a [session credential](Self::seal_session_credential).
    /// [`VaultError::ObjectNotFound`] when none is held for `session_id`.
    /// Requires an unlocked session.
    pub fn open_session_credential(&mut self, session_id: &str) -> Result<Vec<u8>> {
        self.open_object(&session_credential_object_id(session_id))
    }

    /// Delete a [session credential](Self::seal_session_credential): remove
    /// its object file (and a sync-state entry, should one exist). Returns
    /// `true` if a file was removed. Does not require an unlocked session:
    /// the ciphertext is deleted, not decrypted.
    pub fn remove_session_credential(&mut self, session_id: &str) -> Result<bool> {
        let object_id = session_credential_object_id(session_id);
        let path = self.object_file_checked(&object_id)?;
        let existed = path.is_file();
        if existed {
            fs::remove_file(&path).map_err(|e| VaultError::io(&path, e))?;
        }
        let _ledger = self.lock_ledger()?;
        let mut state = self.read_sync_state()?;
        if state.objects.remove(&object_id).is_some() {
            self.write_sync_state(&state)?;
        }
        Ok(existed)
    }

    /// The session ids a [session credential](Self::seal_session_credential)
    /// is held for, from the object files (session credentials are not in the
    /// sync ledger), sorted. Does not require an unlocked session.
    pub fn session_credential_ids(&self) -> Result<Vec<String>> {
        let dir = self.paths.objects_dir();
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(VaultError::io(&dir, error)),
        };
        let mut ids = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|e| VaultError::io(&dir, e))?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if let Some(id) = name
                .strip_prefix("session_")
                .and_then(|rest| rest.strip_suffix("_llm.json"))
                .filter(|id| !id.is_empty())
            {
                ids.push(id.to_string());
            }
        }
        ids.sort();
        Ok(ids)
    }

    /// Seal a **payment method** (the details of a card or bank-transfer
    /// template, as the caller serializes them) under
    /// [`payment_method_object_id`], with the same envelope as every personal
    /// object: a fresh per-secret DEK wrapped under the UMK, **no new crypto**.
    /// Like a session credential it is **not recorded in the sync ledger**: a
    /// payment method belongs to the device that holds it and is never pushed to
    /// the platform or another device. Re-sealing replaces it. Requires an
    /// unlocked session. Returns the object id.
    pub fn seal_payment_method(&mut self, method_id: &str, plaintext: &[u8]) -> Result<String> {
        let id = payment_method_object_id(method_id);
        validate_object_id(&id)?;
        let umk = self.umk_for_sealing()?;
        let object = SealedObject::seal(id.clone(), &umk, plaintext)?;
        self.ensure_objects_dir()?;
        self.write_object(&object)?;
        Ok(id)
    }

    /// Open a [payment method](Self::seal_payment_method).
    /// [`VaultError::ObjectNotFound`] when none is held under `method_id`.
    /// Requires an unlocked session.
    pub fn open_payment_method(&mut self, method_id: &str) -> Result<Vec<u8>> {
        self.open_object(&payment_method_object_id(method_id))
    }

    /// Delete a [payment method](Self::seal_payment_method): remove its object
    /// file. Returns `true` if a file was removed. Does not require an unlocked
    /// session: the ciphertext is deleted, not decrypted.
    pub fn remove_payment_method(&mut self, method_id: &str) -> Result<bool> {
        let object_id = payment_method_object_id(method_id);
        let path = self.object_file_checked(&object_id)?;
        let existed = path.is_file();
        if existed {
            fs::remove_file(&path).map_err(|e| VaultError::io(&path, e))?;
        }
        Ok(existed)
    }

    /// The (sanitized) method ids a [payment method](Self::seal_payment_method)
    /// is held for, from the object files (payment methods are not in the sync
    /// ledger), sorted. Does not require an unlocked session.
    pub fn payment_method_ids(&self) -> Result<Vec<String>> {
        let dir = self.paths.objects_dir();
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(VaultError::io(&dir, error)),
        };
        let mut ids = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|e| VaultError::io(&dir, e))?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if let Some(id) = name
                .strip_prefix(crate::object::PAYMENT_METHOD_PREFIX)
                .and_then(|rest| rest.strip_suffix(".json"))
                .and_then(|rest| rest.strip_suffix(crate::object::PAYMENT_METHOD_SUFFIX))
                .filter(|id| !id.is_empty())
            {
                ids.push(id.to_string());
            }
        }
        ids.sort();
        Ok(ids)
    }

    /// List the (sanitized) object ids of every **named service credential**
    /// sealed in this vault — the `svc/…` namespace — from the sync-state
    /// ledger, sorted. Empty when logged out or none exist. The ids are opaque
    /// metadata (no plaintext), so this does not require an unlocked session; it
    /// backs `ah credentials list --services`.
    pub fn service_credential_ids(&self) -> Result<Vec<String>> {
        // Every service object id sanitizes from `svc/{name}/{service}`, so it
        // shares the `svc_` prefix that no `acct/…` agent-login id can collide
        // with (that namespace sanitizes to `acct_…`).
        let state = self.read_sync_state()?;
        let mut ids: Vec<String> =
            state.objects.keys().filter(|k| k.starts_with("svc_")).cloned().collect();
        ids.sort();
        Ok(ids)
    }

    /// The `secret` of every **named service credential** whose payload
    /// `name` is `name` (the `{name, service, kind, secret}` JSON that
    /// `ah credentials add --service` seals), in id order. Requires an
    /// unlocked session. Callers that need exactly one (the Extras injector,
    /// the endpoint brokers) refuse zero or several, so a launch never
    /// proceeds with an absent or ambiguous secret.
    ///
    /// # Errors
    ///
    /// A locked vault, an object that does not open, or a matching payload
    /// without a `secret` string.
    pub fn service_secrets_named(&mut self, name: &str) -> Result<Vec<zeroize::Zeroizing<String>>> {
        let mut matches = Vec::new();
        for id in self.service_credential_ids()? {
            let bytes = zeroize::Zeroizing::new(self.open_object(&id)?);
            let value: serde_json::Value = serde_json::from_slice(&bytes)?;
            if value.get("name").and_then(|v| v.as_str()) != Some(name) {
                continue;
            }
            // An AWS provisioner's secret is for the minting process alone:
            // this reader serves injectors and brokers, which never see it.
            let injectable = value
                .get("kind")
                .and_then(|v| v.as_str())
                .and_then(crate::ServiceCredentialKind::parse)
                .is_none_or(|k| k.is_injectable());
            if !injectable {
                continue;
            }
            let secret = value.get("secret").and_then(|v| v.as_str()).ok_or(
                VaultError::Malformed("a service credential has no `secret` field"),
            )?;
            matches.push(zeroize::Zeroizing::new(secret.to_string()));
        }
        Ok(matches)
    }

    /// Seal `plaintext` into a personal vault object under `id` (a fresh
    /// per-secret DEK wrapped under the UMK), persist it, and record its
    /// version/epoch in the sync-state ledger. Shared by the agent-login
    /// ([`seal_registry_credential`](Self::seal_registry_credential)) and
    /// service-secret ([`seal_service_credential`](Self::seal_service_credential))
    /// paths — the only difference between them is the id namespace.
    fn seal_personal_object(&mut self, id: String, plaintext: &[u8]) -> Result<String> {
        // Clone the UMK so we don't hold a borrow of `self.session` across the
        // subsequent `&mut self` filesystem writes.
        let umk = self.umk_for_sealing()?;
        let object = SealedObject::seal(id.clone(), &umk, plaintext)?;

        self.ensure_objects_dir()?;
        self.write_object(&object)?;

        let _ledger = self.lock_ledger()?;
        let mut state = self.read_sync_state()?;
        state.record_write(&id);
        self.write_sync_state(&state)?;

        Ok(id)
    }

    /// Open a previously sealed object back to its original plaintext bytes.
    /// Requires an unlocked session; a wrong UMK / tamper yields a crypto error.
    pub fn open_object(&mut self, object_id: &str) -> Result<Vec<u8>> {
        let path = self.object_file_checked(object_id)?;
        if !path.is_file() {
            return Err(VaultError::ObjectNotFound(object_id.to_string()));
        }
        let bytes = fs::read(&path).map_err(|e| VaultError::io(&path, e))?;
        let object: SealedObject = serde_json::from_slice(&bytes)?;
        let umk = {
            let unlocked = self.unlocked()?;
            unlocked.umk.clone()
        };
        object.open(&umk)
    }

    /// Hold the vault's ledger lock until the returned guard is dropped.
    ///
    /// Every read-change-write of the sync-state ledger in this file takes it,
    /// so two processes that both update the ledger (`ah credentials pull` and
    /// the daemon's background sync pass, say) take turns, and neither writes
    /// back a ledger read before the other's change. It is an advisory lock on
    /// `vault/.ledger.lock` (`File::lock`, an exclusive `flock` on Unix and
    /// `LockFileEx` on Windows), released when the guard closes the file, also
    /// if the process dies.
    ///
    /// Re-entrant per thread and vault: a method that holds it may call another
    /// that takes it. A second `flock` on a separate open of the file by the
    /// same thread would wait for itself. Vault methods are synchronous, so
    /// the holder never moves to another thread.
    pub(crate) fn lock_ledger(&self) -> Result<LedgerLock> {
        let dir = self.paths.vault_dir();
        let key = dir.clone();
        let nested = LEDGER_LOCKS_HELD.with(|held| {
            let mut held = held.borrow_mut();
            match held.get_mut(&key) {
                Some(depth) => {
                    *depth += 1;
                    true
                }
                None => false,
            }
        });
        if nested {
            return Ok(LedgerLock { key, file: None });
        }
        create_dir_private(&dir)?;
        let path = dir.join(".ledger.lock");
        let mut options = fs::OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let file = options.open(&path).map_err(|e| VaultError::io(&path, e))?;
        file.lock().map_err(|e| VaultError::io(&path, e))?;
        LEDGER_LOCKS_HELD.with(|held| held.borrow_mut().insert(key.clone(), 1));
        Ok(LedgerLock {
            key,
            file: Some(file),
        })
    }

    /// Read the sync-state ledger (defaulting to empty if missing).
    pub fn read_sync_state(&self) -> Result<SyncState> {
        let path = self.paths.sync_state_file();
        if !path.is_file() {
            return Ok(SyncState::default());
        }
        let text = fs::read_to_string(&path).map_err(|e| VaultError::io(&path, e))?;
        Ok(toml::from_str(&text)?)
    }

    /// Persist the sync-state ledger. Used by the sync client (M4) to advance
    /// per-object versions and the last-sync cursor after a push/pull.
    pub fn write_sync_state_public(&self, state: &SyncState) -> Result<()> {
        self.write_sync_state(state)
    }

    // --- Sync-client support (M4) -------------------------------------------
    //
    // These expose the *opaque sealed object* (never plaintext) so the sync
    // client can transport it without re-implementing the on-disk encoding, and
    // let it seal/open plaintext through the unlocked session. Sealing and
    // opening stay inside the vault so no crypto leaks into the client.

    /// Read a sealed object by id, returning the parsed [`SealedObject`].
    /// `Ok(None)` when the object file does not exist locally.
    pub fn read_sealed_object(&self, object_id: &str) -> Result<Option<SealedObject>> {
        let path = self.object_file_checked(object_id)?;
        if !path.is_file() {
            return Ok(None);
        }
        let bytes = fs::read(&path).map_err(|e| VaultError::io(&path, e))?;
        Ok(Some(serde_json::from_slice(&bytes)?))
    }

    /// Write a sealed object verbatim to `vault/objects/<id>.json` and record
    /// its `version` in the sync-state ledger. Used by `pull` to install a
    /// remote object (already opaque ciphertext) and stamp the authoritative
    /// version the server returned. Does **not** require an unlocked session
    /// (the object is opaque); opening it later does.
    pub fn write_sealed_object(&mut self, object: &SealedObject, version: u64) -> Result<()> {
        validate_object_id(&object.id)?;
        self.ensure_objects_dir()?;
        self.write_object(object)?;
        let _ledger = self.lock_ledger()?;
        let mut state = self.read_sync_state()?;
        state.mark_synced(&object.id, version);
        self.write_sync_state(&state)?;
        Ok(())
    }

    /// Set the recorded version for an object id without rewriting ciphertext.
    /// Used by `push` to stamp the server-acknowledged version locally, which
    /// also records the copy as in step with the platform
    /// ([`SyncState::mark_synced`]).
    pub fn set_object_version(&mut self, object_id: &str, version: u64) -> Result<()> {
        validate_object_id(object_id)?;
        let _ledger = self.lock_ledger()?;
        let mut state = self.read_sync_state()?;
        state.mark_synced(object_id, version);
        self.write_sync_state(&state)
    }

    /// Write a **shared** object verbatim to `vault/objects/<id>.json` and record
    /// its `version` in the sync-state ledger. The team-shared analogue of
    /// [`write_sealed_object`](Self::write_sealed_object): used by the sync
    /// client's `pull` to install a remote shared object (already opaque
    /// ciphertext, provenance verified by the caller) and stamp the authoritative
    /// version the server returned. Does **not** require an unlocked session (the
    /// object is opaque); verifying/opening it does. The object's recorded epoch
    /// is set to its `team_key_epoch` so the ledger reflects the wrapping key.
    pub fn write_shared_object_with_version(
        &mut self,
        object: &SharedObject,
        version: u64,
    ) -> Result<()> {
        validate_object_id(&object.id)?;
        self.ensure_objects_dir()?;
        self.write_shared_object(object)?;
        let _ledger = self.lock_ledger()?;
        let mut state = self.read_sync_state()?;
        state.mark_synced(&object.id, version);
        if let Some(os) = state.objects.get_mut(&object.id) {
            os.epoch = object.team_key_epoch;
        }
        self.write_sync_state(&state)?;
        Ok(())
    }

    /// Open an already-parsed [`SealedObject`] under the unlocked UMK, returning
    /// its plaintext. Lets the sync client decrypt a freshly fetched remote
    /// object before installing it (e.g. to run conflict resolution).
    pub fn open_sealed_object(&mut self, object: &SealedObject) -> Result<Vec<u8>> {
        let umk = {
            let unlocked = self.unlocked()?;
            unlocked.umk.clone()
        };
        object.open(&umk)
    }

    /// The local modification time (Unix seconds) of an object file, for the
    /// sync client's mtime conflict-resolution fallback. `Ok(None)` when the
    /// object does not exist or the platform does not expose an mtime.
    pub fn object_mtime_unix(&self, object_id: &str) -> Result<Option<i64>> {
        let path = self.object_file_checked(object_id)?;
        if !path.is_file() {
            return Ok(None);
        }
        let meta = fs::metadata(&path).map_err(|e| VaultError::io(&path, e))?;
        let modified = match meta.modified() {
            Ok(m) => m,
            Err(_) => return Ok(None),
        };
        let secs = modified.duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).ok();
        Ok(secs)
    }

    // --- Recovery: Emergency Kit / Shamir shards / org escrow (M11) ----------
    //
    // Every recovery path is another PARALLEL wrapping of the UMK (mirroring the
    // per-device + per-unlock-method wrappings) recorded in `vault/recovery.json`.
    // The server never gains a decryption path; org escrow is opt-in and audited
    // because it adds an admin decryption path (a trust-model change).

    /// Read the recovery configuration (`vault/recovery.json`), or
    /// [`VaultError::NoVault`]-style `Ok(None)` semantics: returns `Ok(None)` when
    /// no Emergency Kit has been exported yet on this vault.
    pub fn read_recovery_config(&self) -> Result<Option<RecoveryConfig>> {
        let path = self.paths.recovery_config_file();
        if !path.is_file() {
            return Ok(None);
        }
        let bytes = fs::read(&path).map_err(|e| VaultError::io(&path, e))?;
        Ok(Some(serde_json::from_slice(&bytes)?))
    }

    /// Export (creating if needed) the Emergency Kit: generate a fresh recovery
    /// key wrapping of the live UMK and persist `vault/recovery.json`. Returns the
    /// one-time [`EmergencyKit`] (the recovery key the operator stores offline).
    /// Idempotent re-export after one already exists is rejected — use
    /// [`recovery_rotate`](Self::recovery_rotate) to roll the key.
    pub fn recovery_export(&mut self) -> Result<EmergencyKit> {
        if self.read_recovery_config()?.is_some() {
            return Err(VaultError::AlreadyExists);
        }
        let umk = {
            let unlocked = self.unlocked()?;
            unlocked.umk.clone()
        };
        let (config, kit) = RecoveryConfig::create(&umk, now_unix())?;
        self.ensure_vault_dir()?;
        self.write_recovery_config(&config)?;
        Ok(kit)
    }

    /// Roll the recovery key: re-wrap the live UMK under a fresh recovery key,
    /// invalidate the old Emergency Kit, drop any prior Shamir shards (they encode
    /// the old key), and persist. Returns the new [`EmergencyKit`]. Creates the
    /// config if none exists yet (rotate doubles as a first export).
    pub fn recovery_rotate(&mut self) -> Result<EmergencyKit> {
        let umk = {
            let unlocked = self.unlocked()?;
            unlocked.umk.clone()
        };
        let now = now_unix();
        let (config, kit) = match self.read_recovery_config()? {
            Some(mut config) => {
                let kit = config.rotate(&umk, now)?;
                (config, kit)
            }
            None => RecoveryConfig::create(&umk, now)?,
        };
        self.ensure_vault_dir()?;
        self.write_recovery_config(&config)?;
        Ok(kit)
    }

    /// Shamir-shard the recovery key to `custodians` (`(label, x25519_public)`),
    /// threshold `k`-of-`custodians.len()`. The caller supplies the live recovery
    /// key (held only by the operator, never persisted in plaintext). Persists the
    /// shard policy + encrypted shares and returns them. Requires an existing
    /// Emergency Kit.
    pub fn recovery_shard(
        &mut self,
        recovery_key: &RecoveryKey,
        k: u8,
        custodians: &[(String, [u8; 32])],
    ) -> Result<Vec<CustodianShare>> {
        let mut config = self.read_recovery_config()?.ok_or(VaultError::NoVault)?;
        let shares = config.shard(recovery_key, k, custodians, now_unix())?;
        self.write_recovery_config(&config)?;
        Ok(shares)
    }

    /// Enable **opt-in** organizational escrow: wrap the live UMK to the org's
    /// recovery public key, making an org admin a decryption path. This changes
    /// the trust model and is therefore explicit + audited. Requires an unlocked
    /// session and an existing Emergency Kit. Refuses if escrow is already on.
    pub fn recovery_enable_org_escrow(
        &mut self,
        org_id: &str,
        org_recovery_public: [u8; 32],
    ) -> Result<()> {
        let umk = {
            let unlocked = self.unlocked()?;
            unlocked.umk.clone()
        };
        let mut config = self.read_recovery_config()?.ok_or(VaultError::NoVault)?;
        config.enable_org_escrow(&umk, org_id, org_recovery_public, now_unix())?;
        self.write_recovery_config(&config)?;
        Ok(())
    }

    /// Disable org escrow (remove the admin decryption path), audited. Returns
    /// `true` if escrow was previously enabled.
    pub fn recovery_disable_org_escrow(&mut self) -> Result<bool> {
        let mut config = self.read_recovery_config()?.ok_or(VaultError::NoVault)?;
        let was_enabled = config.disable_org_escrow(now_unix())?;
        if was_enabled {
            self.write_recovery_config(&config)?;
        }
        Ok(was_enabled)
    }

    /// Recover and cache the unlocked session from the Emergency-Kit recovery key
    /// — the fresh-device, zero-knowledge, no-server path. Unwraps the UMK under
    /// the recovery key, then unwraps the identity keys under the UMK. A wrong
    /// recovery key fails with an opaque decryption error.
    pub fn unlock_with_recovery_key(&mut self, recovery_key: &RecoveryKey) -> Result<()> {
        let wrapped = self.read_wrapped()?;
        let config = self.read_recovery_config()?.ok_or(VaultError::NoVault)?;
        let umk = config.recover_umk(recovery_key)?;
        let unlocked = wrapped.unlock_with_umk(umk)?;
        self.store_unlocked(unlocked)?;
        Ok(())
    }

    fn write_recovery_config(&self, config: &RecoveryConfig) -> Result<()> {
        let path = self.paths.recovery_config_file();
        let json = serde_json::to_vec_pretty(config)?;
        write_private(&path, &json)
    }

    // --- Team sharing (M6) ---------------------------------------------------
    //
    // A team's membership + per-member wrapped Team Key + epoch live in
    // `vault/teams/<team>/team.json`. Shared credential objects are stored in the
    // same `vault/objects/` tree as personal objects, but as `SharedObject`s
    // (DEK wrapped to the Team Key). The vault facade persists team state and
    // wires the team-key lifecycle to the on-disk objects; the cryptographic
    // model itself lives in `crate::team`.

    /// Create a team rooted at this vault, generating a fresh Team Key and
    /// wrapping it to each initial member's X25519 public key. `members` is a
    /// list of `(member_id, x25519_public)` pairs. Persists the team state to
    /// `vault/teams/<team>/team.json`. Returns the live [`TeamKey`] so the
    /// creator can immediately seal shared secrets without re-unwrapping.
    pub fn create_team(
        &mut self,
        team_id: &str,
        members: &[(String, [u8; 32])],
    ) -> Result<TeamKey> {
        let sanitized = Self::team_path_component(team_id)?;
        if self.paths.team_state_file(&sanitized).is_file() {
            return Err(VaultError::AlreadyExists);
        }
        let (state, team_key) = TeamState::create(team_id, members)?;
        self.write_team_state(&sanitized, &state)?;
        Ok(team_key)
    }

    /// Read a team's on-disk state, or [`VaultError::TeamNotFound`] if absent.
    pub fn read_team(&self, team_id: &str) -> Result<TeamState> {
        let sanitized = Self::team_path_component(team_id)?;
        let path = self.paths.team_state_file(&sanitized);
        if !path.is_file() {
            return Err(VaultError::TeamNotFound(team_id.to_string()));
        }
        let bytes = fs::read(&path).map_err(|e| VaultError::io(&path, e))?;
        let state: TeamState = serde_json::from_slice(&bytes)?;
        if state.team_id != team_id {
            return Err(VaultError::TeamNotFound(team_id.to_string()));
        }
        Ok(state)
    }

    /// List every team this vault knows about, by logical (unsanitized) team id.
    ///
    /// Used by the M8 refresh flow to discover which team(s) a refreshed
    /// credential has been shared with (so the new signed version is re-wrapped
    /// + queued for sync to each). Returns an empty list when no teams exist.
    pub fn list_team_ids(&self) -> Result<Vec<String>> {
        let dir = self.paths.teams_dir();
        if !dir.is_dir() {
            return Ok(Vec::new());
        }
        let mut ids = Vec::new();
        for entry in fs::read_dir(&dir).map_err(|e| VaultError::io(&dir, e))? {
            let entry = entry.map_err(|e| VaultError::io(&dir, e))?;
            if !entry.path().is_dir() {
                continue;
            }
            let state_file = entry.path().join("team.json");
            if !state_file.is_file() {
                continue;
            }
            let bytes = fs::read(&state_file).map_err(|e| VaultError::io(&state_file, e))?;
            if let Ok(state) = serde_json::from_slice::<TeamState>(&bytes) {
                ids.push(state.team_id);
            }
        }
        ids.sort();
        Ok(ids)
    }

    /// Whether `object_id` is shared with `team_id` — i.e. the team carries a
    /// per-secret authorized-refresher designation for it (set by
    /// `ah credentials share`). The M8 refresh flow uses this to decide whether a
    /// refreshed credential must be re-sealed + re-signed for the team.
    pub fn team_shares_object(&self, team_id: &str, object_id: &str) -> Result<bool> {
        match self.read_team(team_id) {
            Ok(state) => Ok(state.secret_refreshers.contains_key(object_id)),
            Err(VaultError::TeamNotFound(_)) => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Add a member to a team: wrap the current Team Key to the new member's
    /// public key. Requires the live current [`TeamKey`] (obtained via
    /// [`TeamState::unwrap_team_key`]). Does **not** re-encrypt any object.
    pub fn add_team_member(
        &mut self,
        team_id: &str,
        team_key: &TeamKey,
        member_id: &str,
        x25519_public: [u8; 32],
    ) -> Result<()> {
        let sanitized = Self::team_path_component(team_id)?;
        let mut state = self.read_team(team_id)?;
        state.add_member(team_key, member_id, x25519_public)?;
        self.write_team_state(&sanitized, &state)
    }

    /// Seal a credential into a **shared** vault object whose DEK is wrapped to
    /// the team's Team Key, so every current member decrypts. Requires the live
    /// current [`TeamKey`]. Records the object's version/epoch in the sync-state
    /// ledger. Returns the object id.
    pub fn seal_shared_credential(
        &mut self,
        team_id: &str,
        team_key: &TeamKey,
        account: &str,
        agent: &str,
        plaintext: &[u8],
    ) -> Result<String> {
        self.seal_shared_object_under_key(object_id(account, agent), team_id, team_key, plaintext)
    }

    /// Seal a **named service credential** into a team-shared vault object,
    /// keyed by its `(name, service)` id ([`svc_object_id`]). The service-secret
    /// analogue of [`seal_shared_credential`](Self::seal_shared_credential): the
    /// per-secret DEK is wrapped **once** to the team's Team Key (so every
    /// current member decrypts, and membership churn re-wraps that single DEK —
    /// never the payload — via [`SharedObject::rewrap_dek`]). No new crypto.
    /// Requires the live current [`TeamKey`]. Returns the object id.
    pub fn seal_shared_service_credential(
        &mut self,
        name: &str,
        service: &str,
        team_id: &str,
        team_key: &TeamKey,
        plaintext: &[u8],
    ) -> Result<String> {
        self.seal_shared_object_under_key(
            svc_object_id(name, service),
            team_id,
            team_key,
            plaintext,
        )
    }

    /// Seal `plaintext` into a shared vault object under `id` (a fresh per-secret
    /// DEK wrapped to the team's Team Key), persist it, and record its
    /// version/epoch. Shared by the agent-login
    /// ([`seal_shared_credential`](Self::seal_shared_credential)) and
    /// service-secret
    /// ([`seal_shared_service_credential`](Self::seal_shared_service_credential))
    /// share paths — the only difference is the id namespace.
    fn seal_shared_object_under_key(
        &mut self,
        id: String,
        team_id: &str,
        team_key: &TeamKey,
        plaintext: &[u8],
    ) -> Result<String> {
        let object = SharedObject::seal(id.clone(), team_id, team_key, plaintext)?;
        self.ensure_objects_dir()?;
        self.write_shared_object(&object)?;
        let _ledger = self.lock_ledger()?;
        let mut state = self.read_sync_state()?;
        state.record_write(&id);
        self.write_sync_state(&state)?;
        Ok(id)
    }

    /// Open a previously sealed **shared** object under the team's Team Key.
    pub fn open_shared_object(&self, object_id: &str, team_key: &TeamKey) -> Result<Vec<u8>> {
        let object = self
            .read_shared_object(object_id)?
            .ok_or_else(|| VaultError::ObjectNotFound(object_id.to_string()))?;
        object.open(team_key)
    }

    /// Unwrap a team's current Team Key using **this unlocked vault's identity
    /// X25519 keypair** as the member recipient. The vault's identity X25519
    /// public key must be on the team roster (i.e. this user is a member).
    /// Requires an unlocked session. This is the facade entry the `share`/sync
    /// flows use to obtain the live Team Key without exposing the raw keypair.
    pub fn unwrap_team_key_as_identity(&mut self, team_id: &str) -> Result<TeamKey> {
        let state = self.read_team(team_id)?;
        let unlocked = self.unlocked()?;
        state.unwrap_team_key(&unlocked.x25519)
    }

    /// This unlocked vault's **identity X25519 public key** — the recipient key a
    /// team wraps its Team Key to when adding this user as a member. Requires an
    /// unlocked session.
    pub fn identity_x25519_public(&mut self) -> Result<[u8; 32]> {
        let unlocked = self.unlocked()?;
        Ok(unlocked.x25519.public().to_bytes())
    }

    /// Resolve **this user's member id** on a team by matching this unlocked
    /// vault's identity X25519 public key against the team roster. Requires an
    /// unlocked session and membership ([`VaultError::MemberNotFound`] otherwise).
    /// Used by `share` to name the sharer as the default authorized refresher.
    pub fn my_member_id(&mut self, team_id: &str) -> Result<String> {
        let state = self.read_team(team_id)?;
        let mine = {
            let unlocked = self.unlocked()?;
            unlocked.x25519.public().to_bytes()
        };
        state
            .members
            .values()
            .find(|m| m.x25519_public == mine)
            .map(|m| m.id.clone())
            .ok_or_else(|| VaultError::MemberNotFound(crate::hex::encode(&mine)))
    }

    // --- Authorized-refresher provenance (M7) --------------------------------

    /// This vault's published **identity Ed25519 public key** — the key a member
    /// publishes so a team can designate them as an authorized refresher and so
    /// other members can verify their signed shared-secret versions. Reads it from
    /// `vault/umk.json` (it does not require an unlocked session). Returns
    /// [`VaultError::NoVault`] when logged out.
    pub fn identity_ed25519_public(&self) -> Result<[u8; 32]> {
        Ok(self.read_wrapped()?.ed25519_public)
    }

    // --- Chat history bundles (HBR4) -----------------------------------------
    //
    // `ah chat-history export` / `import` move history between devices of one
    // vault as an `AHH1` bundle whose data key is wrapped to this vault's
    // identity X25519 key and which is signed with its identity Ed25519 key
    // (`specs/Encrypted-Chat-History-Database.md` § "Moving history between
    // devices"). These two facades keep the identity private keys inside the
    // vault session, as `unwrap_team_key_as_identity` does for Team Keys.

    /// Sign the SHA-256 `digest` of a chat history bundle with this vault's
    /// identity Ed25519 key, under the bundle signature domain
    /// ([`ah_vault_crypto::sign::ProvenanceSigner::sign_chat_history_bundle`]).
    /// Requires an unlocked session ([`VaultError::Locked`] otherwise).
    pub fn sign_chat_history_bundle(&mut self, digest: &[u8; 32]) -> Result<[u8; 64]> {
        let unlocked = self.unlocked()?;
        Ok(unlocked.ed25519.sign_chat_history_bundle(digest))
    }

    /// Unwrap a key that was wrapped to this vault's identity X25519 public key
    /// with [`ah_vault_crypto::wrap::wrap_to_recipient`]. Fails with a crypto
    /// error for a key wrapped to any other recipient or a tampered blob.
    /// Requires an unlocked session ([`VaultError::Locked`] otherwise).
    pub fn unwrap_with_identity(&mut self, wrapped: &[u8]) -> Result<SymmetricKey> {
        let unlocked = self.unlocked()?;
        Ok(ah_vault_crypto::wrap::unwrap_with_recipient(
            &unlocked.x25519,
            wrapped,
        )?)
    }

    /// Designate the team-wide **authorized refresher** (M7): the member id +
    /// their published Ed25519 public key authorized to write/refresh the team's
    /// shared secrets. Persists the updated team state.
    pub fn set_team_default_refresher(
        &mut self,
        team_id: &str,
        member_id: &str,
        ed25519_public: [u8; 32],
    ) -> Result<()> {
        let sanitized = Self::team_path_component(team_id)?;
        let mut state = self.read_team(team_id)?;
        state.set_default_refresher(member_id, ed25519_public)?;
        self.write_team_state(&sanitized, &state)
    }

    /// Designate a **per-secret authorized-refresher override** (M7) for one
    /// shared object id, taking precedence over the team default for that secret.
    pub fn set_team_secret_refresher(
        &mut self,
        team_id: &str,
        object_id: &str,
        member_id: &str,
        ed25519_public: [u8; 32],
    ) -> Result<()> {
        validate_object_id(object_id)?;
        let sanitized = Self::team_path_component(team_id)?;
        let mut state = self.read_team(team_id)?;
        state.set_secret_refresher(object_id, member_id, ed25519_public)?;
        self.write_team_state(&sanitized, &state)
    }

    /// Seal a credential into a **signed** shared vault object (M7): the DEK is
    /// wrapped to the team's Team Key (so every member decrypts), and the
    /// authorized refresher (`signer_id`, this unlocked vault's identity Ed25519
    /// key) signs `(secret-id, version, ciphertext, timestamp)`. The signed
    /// version is the object's next sync-state version; `timestamp` is the current
    /// wall-clock time in Unix seconds. Requires an unlocked session. Returns the
    /// object id.
    ///
    /// Refreshing an existing shared secret re-runs this: a fresh DEK + a fresh
    /// signature at the bumped version, exactly the M7 refresh path.
    pub fn seal_shared_credential_signed(
        &mut self,
        team_id: &str,
        team_key: &TeamKey,
        account: &str,
        agent: &str,
        plaintext: &[u8],
        signer_id: &str,
    ) -> Result<String> {
        let id = object_id(account, agent);
        // The version this write advances to (1 for a fresh object, else +1).
        let next_version = {
            let state = self.read_sync_state()?;
            state.objects.get(&id).map(|s| s.version + 1).unwrap_or(1)
        };
        let timestamp = now_unix();

        let signer = {
            let unlocked = self.unlocked()?;
            // Clone the identity signer's seed so we don't hold a session borrow
            // across the subsequent &mut self writes. The signer zeroizes on drop.
            unlocked.ed25519.clone_signer()
        };

        let object = SharedObject::seal_signed(
            id.clone(),
            team_id,
            team_key,
            plaintext,
            signer_id,
            &signer,
            next_version,
            timestamp,
        )?;

        self.ensure_objects_dir()?;
        self.write_shared_object(&object)?;
        let _ledger = self.lock_ledger()?;
        let mut state = self.read_sync_state()?;
        state.set_version(&id, next_version);
        self.write_sync_state(&state)?;
        Ok(id)
    }

    /// Open a shared object **only if** its refresher provenance verifies against
    /// the team's authorized refresher (M7). A missing / invalid /
    /// non-authorized-signer signature is rejected before the payload is ever
    /// decrypted. This is the member-side gate every consumer of a shared version
    /// must pass.
    pub fn open_shared_object_verified(
        &self,
        team_id: &str,
        object_id: &str,
        team_key: &TeamKey,
    ) -> Result<Vec<u8>> {
        let team = self.read_team(team_id)?;
        let object = self
            .read_shared_object(object_id)?
            .ok_or_else(|| VaultError::ObjectNotFound(object_id.to_string()))?;
        object.open_verified(&team, team_key)
    }

    /// **Unshare** a shared object (M7): delete its `vault/objects/<id>.json`
    /// file, drop its sync-state entry, and clear any per-secret refresher
    /// override for it on the team. Returns `true` if a shared object file was
    /// removed. The team's Team Key / membership is untouched (other shared
    /// secrets remain readable); truly revoking knowledge an ex-member already
    /// gained still requires upstream rotation (design §"True revocation").
    pub fn unshare_object(&mut self, team_id: &str, object_id: &str) -> Result<bool> {
        let path = self.object_file_checked(object_id)?;
        let sanitized = Self::team_path_component(team_id)?;
        let existed = path.is_file();
        if existed {
            fs::remove_file(&path).map_err(|e| VaultError::io(&path, e))?;
        }
        // Drop the sync-state entry so it is not re-pushed as a live object.
        let _ledger = self.lock_ledger()?;
        let mut state = self.read_sync_state()?;
        if state.objects.remove(object_id).is_some() {
            self.write_sync_state(&state)?;
        }
        // Clear a per-secret refresher override, if the team exists.
        if let Ok(mut team) = self.read_team(team_id) {
            if team.secret_refreshers.remove(object_id).is_some() {
                self.write_team_state(&sanitized, &team)?;
            }
        }
        Ok(existed)
    }

    /// Read an object by id without knowing its kind ahead of time, returning a
    /// discriminated [`LocalObject`]. `Ok(None)` when the file is absent.
    ///
    /// A [`SharedObject`] is attempted first: its JSON carries the `team_id` /
    /// `team_key_epoch` fields a personal [`SealedObject`] lacks, so a personal
    /// object cannot satisfy the shared shape and falls through to the personal
    /// parse. (The reverse is not safe — a shared object *would* parse as a
    /// personal one because serde ignores the extra fields — which is exactly
    /// why the shared attempt comes first.) Used by the sync client to encode the
    /// correct tagged wire variant for each object in the ledger.
    pub fn read_object(&self, object_id: &str) -> Result<Option<LocalObject>> {
        let path = self.object_file_checked(object_id)?;
        if !path.is_file() {
            return Ok(None);
        }
        let bytes = fs::read(&path).map_err(|e| VaultError::io(&path, e))?;
        if let Ok(shared) = serde_json::from_slice::<SharedObject>(&bytes) {
            return Ok(Some(LocalObject::Shared(shared)));
        }
        let personal: SealedObject = serde_json::from_slice(&bytes)?;
        Ok(Some(LocalObject::Personal(personal)))
    }

    /// Read a shared object by id (`Ok(None)` when absent).
    pub fn read_shared_object(&self, object_id: &str) -> Result<Option<SharedObject>> {
        let path = self.object_file_checked(object_id)?;
        if !path.is_file() {
            return Ok(None);
        }
        let bytes = fs::read(&path).map_err(|e| VaultError::io(&path, e))?;
        Ok(Some(serde_json::from_slice(&bytes)?))
    }

    /// Remove a member from a team. This **rotates the Team Key** (epoch `+1`),
    /// re-wraps the new Team Key to the remaining members only, and handles the
    /// affected shared secrets per `eager`:
    ///
    /// - `eager == false` (lazy, default): every shared object of this team is
    ///   marked `must_rotate`; its DEK is rewrapped forward on next access/write.
    /// - `eager == true` ("panic" rotate-all): every shared object's DEK is
    ///   rewrapped from the old Team Key to the new one immediately, **without
    ///   decrypting any payload** ([`SharedObject::rewrap_dek`]).
    ///
    /// Requires the live current (pre-rotation) [`TeamKey`]. Returns a
    /// [`RemovalOutcome`] that surfaces the explicit upstream-rotation follow-up
    /// (re-wrapping does not revoke knowledge the ex-member already gained).
    pub fn remove_team_member(
        &mut self,
        team_id: &str,
        current_team_key: &TeamKey,
        member_id: &str,
        eager: bool,
    ) -> Result<RemovalOutcome> {
        let sanitized = Self::team_path_component(team_id)?;
        let mut state = self.read_team(team_id)?;
        let rotated = state.remove_member(current_team_key, member_id)?;

        // Find every shared object belonging to this team and either rewrap it
        // (eager) or mark it must-rotate (lazy).
        let mut affected = Vec::new();
        let objects_dir = self.paths.objects_dir();
        if objects_dir.is_dir() {
            let entries =
                fs::read_dir(&objects_dir).map_err(|e| VaultError::io(&objects_dir, e))?;
            for entry in entries {
                let entry = entry.map_err(|e| VaultError::io(&objects_dir, e))?;
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("json") {
                    continue;
                }
                let bytes = fs::read(&path).map_err(|e| VaultError::io(&path, e))?;
                // Only shared objects of THIS team are affected; personal objects
                // and other teams' objects do not parse / do not match.
                let mut object: SharedObject = match serde_json::from_slice(&bytes) {
                    Ok(o) => o,
                    Err(_) => continue,
                };
                if object.team_id != *team_id {
                    continue;
                }
                if eager {
                    object.rewrap_dek(&rotated.old, &rotated.new)?;
                } else {
                    object.mark_must_rotate();
                }
                self.write_shared_object(&object)?;
                let _ledger = self.lock_ledger()?;
                let mut sync = self.read_sync_state()?;
                if let Some(os) = sync.objects.get_mut(&object.id) {
                    os.epoch = rotated.new.epoch;
                    os.version += 1;
                    self.write_sync_state(&sync)?;
                }
                affected.push(object.id.clone());
            }
        }

        // A lazy removal leaves objects readable only via the OLD key until they
        // are rewrapped; advancing the team's min_decryption_epoch is deferred to
        // an eager pass. Persist the rotated team state.
        self.write_team_state(&sanitized, &state)?;

        affected.sort();
        let requires_upstream_rotation = !affected.is_empty();
        Ok(RemovalOutcome {
            new_epoch: rotated.new.epoch,
            secrets_to_rotate_upstream: affected.clone(),
            affected_secrets: affected,
            requires_upstream_rotation,
            eager_rewrap: eager,
        })
    }

    /// Lazily rewrap a single shared object that was marked `must_rotate` by a
    /// member removal: rewrap its DEK from the old Team Key to the new one
    /// (without decrypting the payload) and clear the flag. A no-op (returns
    /// `false`) when the object is not marked or is already at the new epoch.
    pub fn lazy_rewrap_shared_object(
        &mut self,
        object_id: &str,
        old_team_key: &TeamKey,
        new_team_key: &TeamKey,
    ) -> Result<bool> {
        let mut object = match self.read_shared_object(object_id)? {
            Some(o) => o,
            None => return Err(VaultError::ObjectNotFound(object_id.to_string())),
        };
        if !object.must_rotate && object.team_key_epoch == new_team_key.epoch {
            return Ok(false);
        }
        object.rewrap_dek(old_team_key, new_team_key)?;
        self.write_shared_object(&object)?;
        Ok(true)
    }

    fn write_team_state(&self, sanitized_team: &str, state: &TeamState) -> Result<()> {
        self.ensure_vault_dir()?;
        let dir = self.paths.team_dir(sanitized_team);
        create_dir_private(&dir)?;
        let path = self.paths.team_state_file(sanitized_team);
        let json = serde_json::to_vec_pretty(state)?;
        write_private(&path, &json)
    }

    fn write_shared_object(&self, object: &SharedObject) -> Result<()> {
        let path = self.object_file_checked(&object.id)?;
        let json = serde_json::to_vec_pretty(object)?;
        write_private(&path, &json)
    }

    // --- private I/O helpers -------------------------------------------------

    fn write_wrapped(&self, wrapped: &WrappedVault) -> Result<()> {
        let path = self.paths.umk_file();
        let json = serde_json::to_vec_pretty(wrapped)?;
        write_private(&path, &json)
    }

    fn write_object(&self, object: &SealedObject) -> Result<()> {
        let path = self.object_file_checked(&object.id)?;
        let json = serde_json::to_vec_pretty(object)?;
        write_private(&path, &json)
    }

    fn write_sync_state(&self, state: &SyncState) -> Result<()> {
        let path = self.paths.sync_state_file();
        let text = toml::to_string_pretty(state)?;
        write_private(&path, text.as_bytes())
    }

    fn write_devices(&self, roster: &DeviceRoster) -> Result<()> {
        let path = self.paths.devices_file();
        let json = serde_json::to_vec_pretty(roster)?;
        write_private(&path, &json)
    }

    /// The device enrollment request this host posted and has not joined with
    /// (`vault/pending-enrollment.json`), if any.
    pub fn pending_enrollment(&self) -> Result<Option<PendingDeviceEnrollment>> {
        let path = self.paths.pending_enrollment_file();
        if !path.is_file() {
            return Ok(None);
        }
        let bytes = fs::read(&path).map_err(|e| VaultError::io(&path, e))?;
        Ok(Some(serde_json::from_slice(&bytes)?))
    }

    /// Persist `pending` (owner-only file in the owner-only vault directory),
    /// replacing any earlier one. Refused once the host is a device of a
    /// vault; a host holding only a copied `umk.json` enrolls like a new one
    /// (decision Q49, [`Vault::join_with_grant`]).
    pub fn save_pending_enrollment(&self, pending: &PendingDeviceEnrollment) -> Result<()> {
        if self.is_initialized() && self.is_device() {
            return Err(VaultError::AlreadyExists);
        }
        self.save_pending_enrollment_beside_foreign_vault(pending)
    }

    /// [`save_pending_enrollment`](Self::save_pending_enrollment) for a host
    /// whose `this-device.json` the caller has found **not** to be this
    /// device's own ([`Self::opens_as_this_device`] is false): a whole vault
    /// directory deployed from another host, which the join will move aside
    /// ([`Self::join_with_grant_moving_aside`], `specs/Self-Hosted-Fleet.md`
    /// §3.2.2). The request is saved beside it, and nothing of it changes.
    pub fn save_pending_enrollment_beside_foreign_vault(
        &self,
        pending: &PendingDeviceEnrollment,
    ) -> Result<()> {
        self.ensure_vault_dir()?;
        let json = serde_json::to_vec_pretty(pending)?;
        write_private(&self.paths.pending_enrollment_file(), &json)
    }

    /// Remove the pending enrollment, if any.
    pub fn clear_pending_enrollment(&self) -> Result<()> {
        let path = self.paths.pending_enrollment_file();
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(VaultError::io(&path, e)),
        }
    }

    /// Where [`Self::pending_enrollment`] is kept.
    pub fn pending_enrollment_path(&self) -> std::path::PathBuf {
        self.paths.pending_enrollment_file()
    }

    fn write_this_device(&self, this: &ThisDevice) -> Result<()> {
        let path = self.paths.this_device_file();
        let json = serde_json::to_vec_pretty(this)?;
        write_private(&path, &json)
    }

    fn ensure_vault_dir(&self) -> Result<()> {
        create_dir_private(&self.paths.vault_dir())
    }

    fn ensure_objects_dir(&self) -> Result<()> {
        self.ensure_vault_dir()?;
        create_dir_private(&self.paths.objects_dir())
    }

    fn object_file_checked(&self, object_id: &str) -> Result<std::path::PathBuf> {
        validate_object_id(object_id)?;
        Ok(self.paths.object_file(object_id))
    }

    fn team_path_component(team_id: &str) -> Result<String> {
        validate_team_id(team_id)?;
        Ok(sanitize_team_id(team_id))
    }
}

impl Drop for Vault {
    fn drop(&mut self) {
        if let Some(p) = self.session_passphrase.as_mut() {
            p.zeroize();
        }
    }
}

/// `roster`'s entry for this host's device: its id **and** both public keys
/// must match `this-device.json`.
fn own_entry<'r>(roster: &'r DeviceRoster, own: &ThisDevice) -> Option<&'r DeviceRecord> {
    roster.devices.iter().find(|device| {
        device.id == own.id
            && device.x25519_public == own.x25519_public
            && device.ed25519_public == own.ed25519_public
    })
}

/// The id a roster change is signed by ([`DeviceRoster::signed_by`]): this
/// host's device id, or empty when it is not a device.
fn signer_id(own: Option<&ThisDevice>) -> String {
    own.map(|own| own.id.clone()).unwrap_or_default()
}

/// The Root Unlock Key of `passphrase` for `wrapped`, checked before a
/// rotation wraps the new UMK under it: it must open this vault's wrapped
/// UMK (a wrong passphrase fails with [`VaultError::Crypto`]), and that UMK
/// must be the unlocked session's. Unchecked, a passphrase that is not this
/// vault's would leave `umk.json` wrapped under a key no one can derive.
fn verified_root_unlock_key(
    wrapped: &WrappedVault,
    passphrase: &str,
    session_umk: &SymmetricKey,
) -> Result<RootUnlockKey> {
    let ruk = PassphraseBackend::from_wrapped(wrapped, passphrase).root_unlock_key()?;
    let umk = unwrap_umk_with_ruk(&ruk, &wrapped.wrapped_umk)?;
    if umk.as_bytes() != session_umk.as_bytes() {
        return Err(VaultError::Malformed(
            "the unlocked session holds another UMK than this vault's umk.json",
        ));
    }
    Ok(ruk)
}

/// The current wall-clock time as Unix seconds (the timestamp signed into a
/// shared-secret provenance record, M7). Falls back to `0` if the system clock
/// is before the Unix epoch (never panics).
fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// A fresh random 128-bit hex token used as a stable per-vault id for the OS
/// keystore entry (so multiple vaults on one host do not collide).
fn new_vault_id() -> String {
    let mut bytes = [0u8; 16];
    OsRng.fill_bytes(&mut bytes);
    crate::hex::encode(&bytes)
}

/// Derive the passkey-PRF Root Unlock Key for a **persisted entry**, honouring
/// the derivation the entry was enrolled under.
///
/// There is deliberately no second implementation of either derivation here:
/// both are in [`crate::unlock::prf`], and this function only decides *which*
/// one the entry needs and enforces the entry-to-context bindings the derivation
/// cannot see (that the entry's RP ID is the vault RP ID, and that the context
/// presents the credential the entry was enrolled with). The pre-M9 duplicate of
/// the HKDF that used to live here is gone — a second copy of a key derivation
/// is a second place for it to drift.
fn passkey_entry_root_unlock_key(
    entry: &WrappedUnlockEntry,
    context: &PasskeyUnlockContext<'_>,
    salt: &[u8; 32],
) -> Result<RootUnlockKey> {
    match entry.prf_derivation {
        PrfDerivation::TwoFactorV2 => {
            if entry.rp_id != VAULT_RP_ID {
                return Err(VaultError::RpIdSeparation(format!(
                    "the enrolled two-factor passkey entry records RP ID `{}`, not `{VAULT_RP_ID}`",
                    entry.rp_id
                )));
            }
            if entry.credential_id != context.credential.credential_id {
                return Err(VaultError::PrfProvenance(format!(
                    "this vault is enrolled to vault-unlock credential `{}`; the ceremony \
                     presented `{}`",
                    entry.credential_id, context.credential.credential_id
                )));
            }
            PasskeyPrfBackend::new(
                context.evaluator,
                context.device_secret,
                entry.vault_id.clone(),
                context.credential.clone(),
                *salt,
            )?
            .root_unlock_key()
        }
        PrfDerivation::SingleFactorV1 => {
            // The M5 path, kept alive **only** so an already-enrolled user can
            // unlock in order to run `migrate_passkey_to_two_factor`. No RP-ID
            // or device-secret binding is applied, because a pre-M9 entry
            // records neither — which is precisely why
            // `operator_privacy_defects()` reports this vault as not
            // operator-private until it is re-enrolled.
            let request = PrfRequest::vault_unlock(context.credential.credential_id.clone(), *salt);
            let output = context.evaluator.evaluate_prf(&request)?;
            legacy_single_factor_root_unlock_key(&output, salt)
        }
    }
}

/// Create a directory tree with owner-only (0700) permissions on Unix.
fn create_dir_private(path: &Path) -> Result<()> {
    if !path.exists() {
        fs::create_dir_all(path).map_err(|e| VaultError::io(path, e))?;
    }
    #[cfg(unix)]
    {
        let meta = fs::metadata(path).map_err(|e| VaultError::io(path, e))?;
        let mut perms = meta.permissions();
        perms.set_mode(0o700);
        fs::set_permissions(path, perms).map_err(|e| VaultError::io(path, e))?;
    }
    Ok(())
}

/// `YYYYMMDDTHHMMSSZ` for `at`, in UTC: the name of a `vault/displaced/`
/// directory, sortable and readable. Computed from the Unix time with the
/// civil-from-days algorithm (<https://howardhinnant.github.io/date_algorithms.html#civil_from_days>),
/// so the crate needs no calendar dependency.
fn displaced_stamp(at: std::time::SystemTime) -> String {
    let secs = at.duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let days = i64::try_from(secs / 86_400).unwrap_or(0);
    let rem = secs % 86_400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}{month:02}{day:02}T{:02}{:02}{:02}Z",
        rem / 3_600,
        (rem % 3_600) / 60,
        rem % 60
    )
}

/// How old a `<name>.tmp` left by an older `ah` must be before
/// [`write_private`] removes it. Older builds wrote through that one
/// deterministic name; a younger one may belong to such a build that is
/// writing now.
const LEGACY_TEMP_STALE_AFTER: std::time::Duration = std::time::Duration::from_secs(10 * 60);

/// Atomically write `data` to `path` with owner-only (0600) permissions on Unix:
/// write a temporary sibling, then rename it over `path`, mirroring
/// `ah-credentials` storage.
///
/// Each write has a temporary file of its own ([`create_private_temp`]), so two
/// processes writing one file at once each rename a complete file of their
/// own, and the last rename wins.
/// With one deterministic `<name>.tmp`, a second writer removed the first's
/// live temporary as a "crashed leftover"; the first then renamed the second's
/// (possibly half-written) file into place and the second's rename failed with
/// "No such file or directory", reported against `path`. That is how `ah
/// credentials pull` failed on xps-nixos on 2026-12-02 while the daemon's
/// vault sync wrote the ledger. Writers that read, change and write the
/// ledger also hold [`Vault::lock_ledger`], so neither loses the other's
/// change.
fn write_private(path: &Path, data: &[u8]) -> Result<()> {
    use std::io::Write as _;

    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    create_dir_private(parent)?;
    remove_stale_legacy_temp(path);
    let (temp_path, mut file) = create_private_temp(parent, path)?;
    let written = file
        .write_all(data)
        .and_then(|()| file.sync_all())
        .map_err(|e| VaultError::io(&temp_path, e));
    drop(file);
    if let Err(error) = written {
        let _ = fs::remove_file(&temp_path);
        return Err(error);
    }
    fs::rename(&temp_path, path).map_err(|e| {
        let _ = fs::remove_file(&temp_path);
        VaultError::io(
            path,
            std::io::Error::new(
                e.kind(),
                format!("renaming {} into place: {e}", temp_path.display()),
            ),
        )
    })
}

/// Create a temporary sibling of `path` that only this write uses:
/// `.<name>.<pid>.<nanoseconds>.<n>.tmp`, created exclusively (`O_CREAT |
/// O_EXCL`, so it is never a symlink followed or a file another writer made)
/// with mode 0600 on Unix, so vault material is never readable at the process
/// umask. A name that exists already (left by a crash, or a clock that went
/// back) is skipped for the next.
fn create_private_temp(parent: &Path, path: &Path) -> Result<(std::path::PathBuf, fs::File)> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let name = path.file_name().and_then(|name| name.to_str()).unwrap_or("vault");
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or_default();
    let mut last_error = None;
    for _ in 0..16 {
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let temp = parent.join(format!(".{name}.{}.{nanos}.{n}.tmp", std::process::id()));
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        match options.open(&temp) {
            Ok(file) => return Ok((temp, file)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => last_error = Some(e),
            Err(e) => return Err(VaultError::io(&temp, e)),
        }
    }
    Err(VaultError::io(
        parent,
        last_error.unwrap_or_else(|| std::io::Error::other("no free temporary name")),
    ))
}

/// Remove the `<name>.tmp` an older build left beside `path`, once it is older
/// than [`LEGACY_TEMP_STALE_AFTER`] and is a regular file. Best effort: it only
/// tidies up.
fn remove_stale_legacy_temp(path: &Path) {
    let legacy = path.with_extension("tmp");
    let Ok(meta) = fs::symlink_metadata(&legacy) else {
        return;
    };
    let stale = meta
        .modified()
        .ok()
        .and_then(|modified| modified.elapsed().ok())
        .is_some_and(|age| age >= LEGACY_TEMP_STALE_AFTER);
    if meta.file_type().is_file() && stale {
        let _ = fs::remove_file(&legacy);
    }
}

thread_local! {
    /// The vault directories whose ledger lock this thread holds, and how many
    /// nested [`Vault::lock_ledger`] guards are open for each.
    static LEDGER_LOCKS_HELD: std::cell::RefCell<std::collections::HashMap<std::path::PathBuf, usize>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

/// A held [`Vault::lock_ledger`]. The outermost guard owns the locked file;
/// closing it releases the lock.
pub(crate) struct LedgerLock {
    key: std::path::PathBuf,
    file: Option<fs::File>,
}

impl Drop for LedgerLock {
    fn drop(&mut self) {
        LEDGER_LOCKS_HELD.with(|held| {
            let mut held = held.borrow_mut();
            if let Some(depth) = held.get_mut(&self.key) {
                *depth -= 1;
                if *depth == 0 {
                    held.remove(&self.key);
                }
            }
        });
        // The outermost guard's file closes here, after the bookkeeping, which
        // releases the lock.
        drop(self.file.take());
    }
}

#[cfg(test)]
mod displaced_stamp_tests {
    use super::displaced_stamp;
    use std::time::{Duration, UNIX_EPOCH};

    /// The name of a `vault/displaced/` directory is the UTC time of the move,
    /// computed without a calendar dependency: check it on known instants,
    /// a leap day among them.
    #[test]
    fn the_stamp_is_the_utc_time_of_the_move() {
        assert_eq!(displaced_stamp(UNIX_EPOCH), "19700101T000000Z");
        assert_eq!(
            displaced_stamp(UNIX_EPOCH + Duration::from_secs(1_795_169_707)),
            "20261120T101507Z"
        );
        assert_eq!(
            displaced_stamp(UNIX_EPOCH + Duration::from_secs(951_868_799)),
            "20000229T235959Z"
        );
    }
}
