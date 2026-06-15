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

use crate::error::{Result, VaultError};
use crate::object::{SealedObject, SyncState, object_id};
use crate::paths::VaultPaths;
use crate::session::SessionCache;
use crate::umk::{UnlockedVault, WrappedVault};
use std::fs;
use std::path::Path;
use std::time::Duration;

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

/// The local single-user vault rooted at a credentials storage directory.
#[derive(Debug)]
pub struct Vault {
    paths: VaultPaths,
    session: SessionCache,
}

impl Vault {
    /// Open the vault rooted at `credentials_dir` (the same directory
    /// `ah-credentials`' `CredentialsConfig::storage_dir()` resolves to). This
    /// does **not** touch the filesystem; call [`is_initialized`](Vault::is_initialized)
    /// to learn whether a vault exists here.
    pub fn open(credentials_dir: impl Into<std::path::PathBuf>) -> Self {
        Self {
            paths: VaultPaths::new(credentials_dir),
            session: SessionCache::new(),
        }
    }

    /// Open the vault with a custom session TTL (tests / short shells).
    pub fn open_with_ttl(credentials_dir: impl Into<std::path::PathBuf>, ttl: Duration) -> Self {
        Self {
            paths: VaultPaths::new(credentials_dir),
            session: SessionCache::with_ttl(ttl),
        }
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
        self.write_sync_state(&SyncState::default())?;
        self.session.store(unlocked);
        Ok(())
    }

    /// Unlock the vault with the passphrase, caching the session. A wrong
    /// passphrase yields [`VaultError::Crypto`]`(Decryption)`. Returns
    /// [`VaultError::NoVault`] when logged out.
    pub fn unlock(&mut self, passphrase: &str) -> Result<()> {
        let wrapped = self.read_wrapped()?;
        let unlocked = wrapped.unlock(passphrase)?;
        self.session.store(unlocked);
        Ok(())
    }

    /// Explicitly lock the session (zeroizing the cached UMK + keys).
    pub fn lock(&mut self) {
        self.session.lock();
    }

    /// Borrow the unlocked vault, or [`VaultError::Locked`] if no live session.
    fn unlocked(&mut self) -> Result<&UnlockedVault> {
        self.session.get().ok_or(VaultError::Locked)
    }

    /// Read the wrapped-UMK blob, or [`VaultError::NoVault`] if absent.
    pub fn read_wrapped(&self) -> Result<WrappedVault> {
        let path = self.paths.umk_file();
        if !path.is_file() {
            return Err(VaultError::NoVault);
        }
        let bytes = fs::read(&path).map_err(|e| VaultError::io(&path, e))?;
        Ok(serde_json::from_slice(&bytes)?)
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
        let id = object_id(account, agent);
        // Clone the UMK so we don't hold a borrow of `self.session` across the
        // subsequent `&mut self` filesystem writes.
        let umk = {
            let unlocked = self.unlocked()?;
            unlocked.umk.clone()
        };
        let object = SealedObject::seal(id.clone(), &umk, plaintext)?;

        self.ensure_objects_dir()?;
        self.write_object(&object)?;

        let mut state = self.read_sync_state()?;
        state.record_write(&id);
        self.write_sync_state(&state)?;

        Ok(id)
    }

    /// Open a previously sealed object back to its original plaintext bytes.
    /// Requires an unlocked session; a wrong UMK / tamper yields a crypto error.
    pub fn open_object(&mut self, object_id: &str) -> Result<Vec<u8>> {
        let path = self.paths.object_file(object_id);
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

    /// Read the sync-state ledger (defaulting to empty if missing).
    pub fn read_sync_state(&self) -> Result<SyncState> {
        let path = self.paths.sync_state_file();
        if !path.is_file() {
            return Ok(SyncState::default());
        }
        let text = fs::read_to_string(&path).map_err(|e| VaultError::io(&path, e))?;
        Ok(toml::from_str(&text)?)
    }

    // --- private I/O helpers -------------------------------------------------

    fn write_wrapped(&self, wrapped: &WrappedVault) -> Result<()> {
        let path = self.paths.umk_file();
        let json = serde_json::to_vec_pretty(wrapped)?;
        write_private(&path, &json)
    }

    fn write_object(&self, object: &SealedObject) -> Result<()> {
        let path = self.paths.object_file(&object.id);
        let json = serde_json::to_vec_pretty(object)?;
        write_private(&path, &json)
    }

    fn write_sync_state(&self, state: &SyncState) -> Result<()> {
        let path = self.paths.sync_state_file();
        let text = toml::to_string_pretty(state)?;
        write_private(&path, text.as_bytes())
    }

    fn ensure_vault_dir(&self) -> Result<()> {
        create_dir_private(&self.paths.vault_dir())
    }

    fn ensure_objects_dir(&self) -> Result<()> {
        self.ensure_vault_dir()?;
        create_dir_private(&self.paths.objects_dir())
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

/// Atomically write `data` to `path` with owner-only (0600) permissions on Unix
/// (write to a temp sibling then rename), mirroring `ah-credentials` storage.
fn write_private(path: &Path, data: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        create_dir_private(parent)?;
    }
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, data).map_err(|e| VaultError::io(&tmp, e))?;
    #[cfg(unix)]
    {
        let meta = fs::metadata(&tmp).map_err(|e| VaultError::io(&tmp, e))?;
        let mut perms = meta.permissions();
        perms.set_mode(0o600);
        fs::set_permissions(&tmp, perms).map_err(|e| VaultError::io(&tmp, e))?;
    }
    fs::rename(&tmp, path).map_err(|e| VaultError::io(path, e))?;
    Ok(())
}
