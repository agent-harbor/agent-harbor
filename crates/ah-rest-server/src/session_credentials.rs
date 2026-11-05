// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A REST session's LLM credential at rest: the vault.
//!
//! A task may name its own LLM provider (`llmProvider`) with a configured API
//! key. The key reaches the agent's environment at launch and is never written
//! to the session's record, the database or a log
//! (`models::persisted_llm_provider_json` keeps the endpoint only). A Dormant
//! session relaunched after the server restarts still needs it, so the key is
//! kept where Agent Harbor keeps every credential at rest: the device vault
//! (`specs/Platform-Login-and-Credential-Sync.md`, "Cryptographic
//! Architecture"), as a **session credential**
//! (`ah_vault::Vault::seal_session_credential`): sealed under the vault's
//! envelope, local to this device (never synced), and scoped to the one
//! session.
//!
//! Its lifetime is the session's ([`crate::models::DatabaseSessionStore`]):
//! - sealed when the session is created;
//! - read only by a relaunch that has no key in memory (after a restart);
//! - removed when the session completes, fails (a task refused before it
//!   starts included), is cancelled or is deleted. The removal is made by
//!   an observer of the session lifecycle journal
//!   ([`forget_on_lifecycle_event`]), which every status write passes,
//!   whichever path made it (a REST update, the recorder's published
//!   status, a deletion); the store's start-up sweep forgets what ended
//!   while the server was down.
//!
//! A relaunch whose key cannot be read (no vault, a vault that does not
//! unlock, no entry for the session) is refused with the reason, and never
//! falls back to another credential.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// Where a session's LLM credential is kept at rest. Every message is free
/// of the secret.
pub trait SessionCredentials: Send + Sync + std::fmt::Debug {
    /// Keep `secret` for `session_id`, replacing any held.
    ///
    /// # Errors
    ///
    /// When it cannot be kept (no vault, a vault that does not unlock, a write
    /// that fails).
    fn store(&self, session_id: &str, secret: &str) -> Result<(), String>;

    /// The secret kept for `session_id`.
    ///
    /// # Errors
    ///
    /// When there is none, or it cannot be read.
    fn load(&self, session_id: &str) -> Result<zeroize::Zeroizing<String>, String>;

    /// Forget the secret kept for `session_id`; `Ok(true)` when one was held.
    ///
    /// # Errors
    ///
    /// When the removal fails.
    fn remove(&self, session_id: &str) -> Result<bool, String>;

    /// The sessions a secret is kept for.
    ///
    /// # Errors
    ///
    /// When they cannot be listed.
    fn held_sessions(&self) -> Result<Vec<String>, String>;
}

/// The lifecycle journal's observer that forgets a session's kept credential
/// when the session ends for good ([`status_ends_the_credential`]) or is
/// removed. Synchronous (a file removal, no unlock); a failure is logged
/// without the secret, and the start-up sweep retries it.
pub fn forget_on_lifecycle_event(
    credentials: &dyn SessionCredentials,
    event: &ah_rest_api_contract::SessionLifecycleEvent,
) {
    let removed = matches!(
        event.kind,
        ah_rest_api_contract::SessionLifecycleKind::SessionRemoved
    );
    if !removed && !status_ends_the_credential(&event.status) {
        return;
    }
    if let Err(reason) = credentials.remove(&event.session_id) {
        tracing::warn!(
            session_id = %event.session_id,
            %reason,
            "the session's kept LLM credential could not be removed"
        );
    }
}

/// A shared store.
pub type SharedSessionCredentials = Arc<dyn SessionCredentials>;

/// The production store: the vault in the daemon's credential registry
/// directory, unlocked with `AH_VAULT_PASSPHRASE` when the daemon was given
/// one and with the OS keystore otherwise, as `VaultEndpointCredentials`
/// unlocks it. The vault is opened, unlocked and locked again for each
/// operation, so no unlocked session outlives it.
pub struct VaultSessionCredentials {
    credentials_dir: PathBuf,
    passphrase: Option<zeroize::Zeroizing<String>>,
    /// The vault's object and sync-state files are read-modify-written;
    /// this process's sealers and removers take turns.
    writes: Mutex<()>,
}

impl std::fmt::Debug for VaultSessionCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VaultSessionCredentials")
            .field("credentials_dir", &self.credentials_dir)
            .field(
                "passphrase",
                &self.passphrase.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

impl VaultSessionCredentials {
    /// A store over the vault in `credentials_dir`.
    pub fn new(credentials_dir: PathBuf, passphrase: Option<String>) -> Self {
        Self {
            credentials_dir,
            passphrase: passphrase.filter(|p| !p.is_empty()).map(zeroize::Zeroizing::new),
            writes: Mutex::new(()),
        }
    }

    /// The store of a daemon whose credential registry lives in
    /// `credentials_dir`, with the passphrase from `AH_VAULT_PASSPHRASE` if
    /// the daemon's environment holds one.
    pub fn from_environment(credentials_dir: PathBuf) -> Self {
        Self::new(credentials_dir, std::env::var("AH_VAULT_PASSPHRASE").ok())
    }

    fn unlocked(&self) -> Result<ah_vault::Vault, String> {
        let mut vault = ah_vault::Vault::open(&self.credentials_dir);
        if !vault.is_initialized() {
            return Err("there is no vault on this device (`ah credentials init`)".to_string());
        }
        match &self.passphrase {
            Some(passphrase) => vault.unlock(passphrase),
            None => vault.unlock_with_method(ah_vault::UnlockMethod::OsKeychain, None),
        }
        .map_err(|error| format!("the vault could not be unlocked: {error}"))?;
        Ok(vault)
    }
}

impl SessionCredentials for VaultSessionCredentials {
    fn store(&self, session_id: &str, secret: &str) -> Result<(), String> {
        let _turn = self.writes.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut vault = self.unlocked()?;
        let sealed = vault
            .seal_session_credential(session_id, secret.as_bytes())
            .map(|_| ())
            .map_err(|error| format!("the vault could not keep it: {error}"));
        vault.lock();
        sealed
    }

    fn load(&self, session_id: &str) -> Result<zeroize::Zeroizing<String>, String> {
        let mut vault = self.unlocked()?;
        let opened = vault.open_session_credential(session_id);
        vault.lock();
        let bytes = zeroize::Zeroizing::new(opened.map_err(|error| match error {
            ah_vault::VaultError::ObjectNotFound(_) => {
                format!("the vault holds no LLM credential for session {session_id}")
            }
            other => format!("the vault could not be read: {other}"),
        })?);
        String::from_utf8(bytes.to_vec())
            .map(zeroize::Zeroizing::new)
            .map_err(|_| "the vault's credential for the session is not text".to_string())
    }

    fn remove(&self, session_id: &str) -> Result<bool, String> {
        let _turn = self.writes.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut vault = ah_vault::Vault::open(&self.credentials_dir);
        if !vault.is_initialized() {
            return Ok(false);
        }
        vault
            .remove_session_credential(session_id)
            .map_err(|error| format!("the vault could not remove it: {error}"))
    }

    fn held_sessions(&self) -> Result<Vec<String>, String> {
        let vault = ah_vault::Vault::open(&self.credentials_dir);
        if !vault.is_initialized() {
            return Ok(Vec::new());
        }
        vault
            .session_credential_ids()
            .map_err(|error| format!("the vault could not list them: {error}"))
    }
}

/// Whether a session in `status` has ended for good, so its credential is no
/// longer needed: completed, failed (a launch refused before it started
/// included) or cancelled. `Stopped` and `Paused` are Dormant and resumable,
/// so their credential is kept.
pub fn status_ends_the_credential(status: &ah_rest_api_contract::SessionStatus) -> bool {
    use ah_rest_api_contract::SessionStatus;
    matches!(
        status,
        SessionStatus::Completed | SessionStatus::Failed | SessionStatus::Cancelled
    )
}
