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
//! - sealed when the session is created, *before* anything of it exists
//!   (Agent Session Supervision §3.1 rule 3): a vault that exists but does
//!   not unlock refuses the creation ([`locked_vault_refusal`]), and an
//!   entry whose session row then fails to commit is removed;
//! - referred to, never copied, by a supervised launch's capsule
//!   ([`session_credential_reference`], a `vault://` reference);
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
    /// When it cannot be kept, and why ([`StoreFailure`]): no vault, a vault
    /// that does not unlock, a write that fails.
    fn store(&self, session_id: &str, secret: &str) -> Result<(), StoreFailure>;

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

    /// Whether a secret is kept for `session_id`, without reading it (no
    /// unlock).
    ///
    /// # Errors
    ///
    /// When the held sessions cannot be listed.
    fn holds(&self, session_id: &str) -> Result<bool, String> {
        Ok(self.held_sessions()?.iter().any(|held| held == session_id))
    }
}

/// Why [`SessionCredentials::store`] kept nothing. Every message is free of
/// the secret. The kinds are told apart because a session creation treats
/// them differently (`crate::models::DatabaseSessionStore`): a vault that
/// exists and does not unlock refuses the creation (Agent Session
/// Supervision §3.1 rule 3), the others do not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreFailure {
    /// There is no vault to keep it in.
    NoVault(String),
    /// The vault exists and did not unlock.
    Locked(String),
    /// The vault unlocked and could not keep it.
    Failed(String),
}

impl std::fmt::Display for StoreFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoVault(reason) | Self::Locked(reason) | Self::Failed(reason) => {
                f.write_str(reason)
            }
        }
    }
}

impl std::error::Error for StoreFailure {}

impl From<VaultUnlockFailure> for StoreFailure {
    fn from(failure: VaultUnlockFailure) -> Self {
        match failure {
            VaultUnlockFailure::NoVault(reason) => Self::NoVault(reason),
            VaultUnlockFailure::Locked(reason) => Self::Locked(reason),
        }
    }
}

/// The refusal of a session creation whose one-off LLM credential cannot be
/// held because the vault is locked (`reason`, from [`StoreFailure::Locked`]):
/// Agent Session Supervision §3.1 rule 3, "A launch with a one-off key is
/// refused, before anything starts, when the vault is locked; the error asks
/// the owner to unlock it." The daemon unlocks its vault as
/// [`unlock_vault`] does, so that is what the owner is told to provide.
pub fn locked_vault_refusal(reason: &str) -> String {
    format!(
        "the vault is locked, so the task's one-off LLM provider key cannot be held for its \
         session and nothing was created: unlock the vault for this daemon (give it \
         AH_VAULT_PASSPHRASE or AH_VAULT_PASSPHRASE_FILE, or enroll the OS keystore) and \
         create the task again ({reason})"
    )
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
/// directory, unlocked with `AH_VAULT_PASSPHRASE` (or `AH_VAULT_PASSPHRASE_FILE`)
/// when the daemon was given one and with the OS keystore otherwise, as `VaultEndpointCredentials`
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
    /// `credentials_dir`, with the passphrase from `AH_VAULT_PASSPHRASE`, or the file
    /// `AH_VAULT_PASSPHRASE_FILE` names, if the daemon's environment holds one
    /// (`ah_vault::passphrase_from_environment`).
    pub fn from_environment(credentials_dir: PathBuf) -> Self {
        Self::new(credentials_dir, ah_vault::passphrase_from_environment())
    }

    fn unlocked(&self) -> Result<ah_vault::Vault, VaultUnlockFailure> {
        unlock_vault(
            &self.credentials_dir,
            self.passphrase.as_ref().map(|passphrase| passphrase.as_str()),
        )
    }
}

/// Why the vault of a credentials directory could not be unlocked
/// ([`unlock_vault`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VaultUnlockFailure {
    /// There is no vault in the directory.
    NoVault(String),
    /// The vault exists and did not unlock.
    Locked(String),
}

/// Open the vault in `credentials_dir` and unlock it, as the server's
/// vault-backed stores do for each operation: with `passphrase` when the
/// server was given one, else with the OS keystore. The caller locks it again
/// when its operation ends (`ah_vault::Vault::lock`).
///
/// # Errors
///
/// [`VaultUnlockFailure`], with a message free of any secret.
pub fn unlock_vault(
    credentials_dir: &std::path::Path,
    passphrase: Option<&str>,
) -> Result<ah_vault::Vault, VaultUnlockFailure> {
    let mut vault = ah_vault::Vault::open(credentials_dir);
    if !vault.is_initialized() {
        return Err(VaultUnlockFailure::NoVault(
            "there is no vault on this device (`ah credentials init`)".to_string(),
        ));
    }
    match passphrase {
        Some(passphrase) => vault.unlock(passphrase),
        None => vault.unlock_with_method(ah_vault::UnlockMethod::OsKeychain, None),
    }
    .map_err(|error| {
        VaultUnlockFailure::Locked(format!("the vault could not be unlocked: {error}"))
    })?;
    Ok(vault)
}

impl SessionCredentials for VaultSessionCredentials {
    fn store(&self, session_id: &str, secret: &str) -> Result<(), StoreFailure> {
        let _turn = self.writes.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut vault = self.unlocked()?;
        let sealed = vault
            .seal_session_credential(session_id, secret.as_bytes())
            .map(|_| ())
            .map_err(|error| StoreFailure::Failed(format!("the vault could not keep it: {error}")));
        vault.lock();
        sealed
    }

    fn load(&self, session_id: &str) -> Result<zeroize::Zeroizing<String>, String> {
        let mut vault =
            self.unlocked().map_err(|failure| StoreFailure::from(failure).to_string())?;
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

/// The scheme of [`session_credential_reference`].
const SESSION_CREDENTIAL_REFERENCE_PREFIX: &str = "vault://session/";
/// What follows the session id in [`session_credential_reference`].
const SESSION_CREDENTIAL_REFERENCE_SUFFIX: &str = "/llm";

/// The `vault://` reference a supervised launch's capsule records for the
/// one-off LLM credential held for `session_id`
/// (`specs/Agent-Session-Supervision.md` §3.1 rule 3: "the capsule records the
/// variable name and a `vault://` reference to the entry, never the value").
///
/// It names the entry by its canonical vault id, `session/{session_id}/llm`,
/// the id `ah_vault::session_credential_object_id` sanitizes into the entry's
/// file name, so the reference reads as the entry it points at. The ledger's
/// capsule validator accepts any `vault://` reference without whitespace
/// (`ah_local_db::session_obligations`); a session id has none.
/// [`session_of_credential_reference`] reads it back.
pub fn session_credential_reference(session_id: &str) -> String {
    format!(
        "{SESSION_CREDENTIAL_REFERENCE_PREFIX}{session_id}{SESSION_CREDENTIAL_REFERENCE_SUFFIX}"
    )
}

/// The session whose held credential `reference` names, when it is a
/// [`session_credential_reference`]; `None` for any other reference.
pub fn session_of_credential_reference(reference: &str) -> Option<&str> {
    reference
        .strip_prefix(SESSION_CREDENTIAL_REFERENCE_PREFIX)?
        .strip_suffix(SESSION_CREDENTIAL_REFERENCE_SUFFIX)
        .filter(|session_id| !session_id.is_empty() && !session_id.contains('/'))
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

#[cfg(test)]
mod tests {
    //! The daemon's vault-backed stores take the vault passphrase from the
    //! environment as the daemon's own vault unlock does
    //! (`ah_vault::passphrase_from_environment`): a headless deployment that
    //! names only `AH_VAULT_PASSPHRASE_FILE` (Self-Hosted-Fleet.md §3.2.1,
    //! "Vault") must not leave them locked.

    use super::*;
    use crate::endpoint_brokers::{EndpointCredentials as _, VaultEndpointCredentials};
    use crate::payment_methods::{PaymentMethods as _, VaultPaymentMethods};
    use crate::sub_session_workspace::tests::TestLog;
    use ah_config_types::data_sources::CredentialReference;
    use std::path::Path;

    const PASS: &str = "correct horse battery staple";

    /// A credentials directory holding a vault created with [`PASS`], locked.
    fn vault_dir() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut vault = ah_vault::Vault::open(dir.path());
        vault.create(PASS).expect("create the vault");
        vault.lock();
        dir
    }

    /// A file holding `content`, in a directory of its own.
    fn passphrase_file(content: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("vault-passphrase");
        std::fs::write(&path, content).expect("write the passphrase file");
        (dir, path)
    }

    /// Whether each of the three stores built `from_environment` over
    /// `credentials` unlocks the vault: each makes a call that fails with "the
    /// vault holds no …" once unlocked and "could not be unlocked" otherwise.
    fn stores_unlock(credentials: &Path, log: &mut TestLog) -> [bool; 3] {
        let session = VaultSessionCredentials::from_environment(credentials.to_path_buf())
            .load("no-such-session")
            .err()
            .unwrap_or_default();
        let payment = VaultPaymentMethods::from_environment(credentials.to_path_buf())
            .load("no-such-method")
            .err()
            .unwrap_or_default();
        let endpoint = VaultEndpointCredentials::from_environment(credentials.to_path_buf())
            .resolve(&CredentialReference::parse("vault:no-such-credential").expect("reference"))
            .err()
            .unwrap_or_default();
        log.record(format!(
            "session: {session}\npayment: {payment}\nendpoint: {endpoint}"
        ));
        [session, payment, endpoint].map(|error| error.contains("the vault holds no"))
    }

    #[test]
    #[serial_test::serial(env)]
    fn the_stores_unlock_with_the_passphrase_file() {
        let mut log = TestLog::new("session_credentials_stores_unlock_with_the_passphrase_file");
        let _env = crate::test_env::EnvSnapshot::take();
        let vault = vault_dir();
        let (_secrets, file) = passphrase_file(&format!("{PASS}\n"));
        std::env::remove_var(ah_vault::VAULT_PASSPHRASE_ENV);
        std::env::set_var(ah_vault::VAULT_PASSPHRASE_FILE_ENV, &file);
        assert_eq!(
            stores_unlock(vault.path(), &mut log),
            [true; 3],
            "the passphrase file must unlock every store"
        );

        // The variable wins over the file: a wrong one leaves them locked
        // even beside the right file.
        std::env::set_var(ah_vault::VAULT_PASSPHRASE_ENV, "not the passphrase");
        assert_eq!(
            stores_unlock(vault.path(), &mut log),
            [false; 3],
            "AH_VAULT_PASSPHRASE must win over the file"
        );
    }

    #[test]
    #[serial_test::serial(env)]
    fn an_empty_or_missing_passphrase_file_leaves_the_stores_locked() {
        let mut log =
            TestLog::new("session_credentials_an_empty_or_missing_passphrase_file_leaves_locked");
        let _env = crate::test_env::EnvSnapshot::take();
        let vault = vault_dir();
        std::env::remove_var(ah_vault::VAULT_PASSPHRASE_ENV);

        let (_secrets, empty) = passphrase_file("\n");
        std::env::set_var(ah_vault::VAULT_PASSPHRASE_FILE_ENV, &empty);
        assert_eq!(
            stores_unlock(vault.path(), &mut log),
            [false; 3],
            "an empty file"
        );

        std::env::set_var(
            ah_vault::VAULT_PASSPHRASE_FILE_ENV,
            empty.with_file_name("absent"),
        );
        assert_eq!(
            stores_unlock(vault.path(), &mut log),
            [false; 3],
            "a missing file"
        );
    }

    /// Credentials kept in memory, recording each removal.
    #[derive(Debug, Default)]
    struct Recorded(std::sync::Mutex<Vec<String>>);

    impl SessionCredentials for Recorded {
        fn store(&self, _session_id: &str, _secret: &str) -> Result<(), StoreFailure> {
            Ok(())
        }
        fn load(&self, _session_id: &str) -> Result<zeroize::Zeroizing<String>, String> {
            Err("none".to_string())
        }
        fn remove(&self, session_id: &str) -> Result<bool, String> {
            self.0.lock().expect("removals").push(session_id.to_string());
            Ok(true)
        }
        fn held_sessions(&self) -> Result<Vec<String>, String> {
            Ok(Vec::new())
        }
    }

    /// Hub Hot-Path Performance L9: a session placed after it was created is
    /// published as `session_status_changed` with its status unchanged and
    /// the new executor. A running session's credential is not forgotten for
    /// it; it is when the session ends.
    #[test]
    fn an_executor_only_change_forgets_no_credential() {
        let event = |kind, status: ah_rest_api_contract::SessionStatus| {
            ah_rest_api_contract::SessionLifecycleEvent {
                kind,
                session_id: "s-1".to_string(),
                status: status.clone(),
                previous_status: Some(status),
                agent: None,
                repo: None,
                created_at: None,
                updated_at: None,
                ended_at: None,
                executor: Some("exec-a".to_string()),
                origin_front_end: Default::default(),
                host: None,
                title: None,
                description: None,
                handle: None,
                branch: None,
                withheld: Vec::new(),
                at: chrono::Utc::now(),
            }
        };
        let credentials = Recorded::default();
        for status in [
            ah_rest_api_contract::SessionStatus::Queued,
            ah_rest_api_contract::SessionStatus::Running,
            ah_rest_api_contract::SessionStatus::Paused,
        ] {
            forget_on_lifecycle_event(
                &credentials,
                &event(
                    ah_rest_api_contract::SessionLifecycleKind::SessionStatusChanged,
                    status,
                ),
            );
        }
        assert!(credentials.0.lock().expect("removals").is_empty());
        forget_on_lifecycle_event(
            &credentials,
            &event(
                ah_rest_api_contract::SessionLifecycleKind::SessionCompleted,
                ah_rest_api_contract::SessionStatus::Completed,
            ),
        );
        assert_eq!(
            *credentials.0.lock().expect("removals"),
            vec!["s-1".to_string()]
        );
    }
}
