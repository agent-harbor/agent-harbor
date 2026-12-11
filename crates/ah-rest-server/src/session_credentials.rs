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
//! - deleted when the session's obligation becomes terminal (SS-2) or the
//!   session is removed (§3.1 rule 3, "Deletion", operator decision
//!   2026-12-10), never at a `Failed` or `Cancelled` status while the
//!   obligation is open: such a session may still be recovered, and its
//!   recovery needs the key. The decision is [`credential_has_ended`]; it is
//!   applied where the daemon commits a terminal obligation (the executor's
//!   completion gate, `SessionStore::forget_session_llm_credential`), by an
//!   observer of the session lifecycle journal ([`forget_on_lifecycle_event`]),
//!   which every status write and removal passes whichever path made it, and
//!   by the store's start-up sweep, for what ended while the server was down.
//!
//! Two cases the specification does not settle keep the deletion they had
//! before the decision, each pending an operator question (milestone M4,
//! deliverable 10): a session with no managed obligation (one that never
//! launched, or a legacy record) is deleted at `Completed`, `Failed` or
//! `Cancelled`; and a `Completed` status deletes the entry even while the
//! obligation is open.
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

    /// Whether a secret could be kept now, without keeping one: the check a
    /// task creation makes before anything of it is written (§3.1 rule 3,
    /// [`VaultLocked`]). The default, for stores with nothing to unlock,
    /// always can.
    ///
    /// # Errors
    ///
    /// As [`Self::store`] would fail for want of an unlocked vault
    /// ([`StoreFailure::NoVault`], [`StoreFailure::Locked`]).
    fn check_unlocks(&self) -> Result<(), StoreFailure> {
        Ok(())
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

/// A task creation refused because its one-off LLM provider key cannot be
/// held: the vault exists and is locked (Agent Session Supervision §3.1 rule
/// 3). Its message is [`locked_vault_refusal`], which asks the owner to
/// unlock the vault and holds no secret. REST answers it `423 Locked` with the
/// code `vault-locked` (`crate::error::ServerError::VaultLocked`); a
/// supervised launch answers it `refused`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{}", locked_vault_refusal(.reason))]
pub struct VaultLocked {
    /// Why the vault did not unlock ([`StoreFailure::Locked`]).
    pub reason: String,
}

/// The one-off LLM provider key `request` carries (`llmProvider.apiKey`), the
/// key §3.1 rule 3 holds in the vault; `None` for no key, an empty one, or a
/// placeholder (the operator's own credential, resolved at launch, never a
/// key the task carries).
pub fn one_off_key(request: &ah_rest_api_contract::CreateTaskRequest) -> Option<&str> {
    request
        .llm_provider
        .as_ref()
        .filter(|provider| !provider.api_key_is_placeholder && !provider.api_key.is_empty())
        .map(|provider| provider.api_key.as_str())
}

/// Whether `credentials` can hold a one-off key now ([`SessionCredentials::check_unlocks`]),
/// as a task creation asks before it writes anything. Only a vault that
/// exists and does not unlock refuses; no vault, or a check that cannot run,
/// lets the creation go on to the seal, which decides as it always did.
///
/// # Errors
///
/// [`VaultLocked`].
pub async fn check_one_off_key_can_be_held(
    credentials: &SharedSessionCredentials,
) -> Result<(), VaultLocked> {
    let checking = Arc::clone(credentials);
    match tokio::task::spawn_blocking(move || checking.check_unlocks()).await {
        Ok(Err(StoreFailure::Locked(reason))) => Err(VaultLocked { reason }),
        Ok(Ok(()) | Err(StoreFailure::NoVault(_) | StoreFailure::Failed(_))) => Ok(()),
        Err(error) => {
            tracing::warn!(%error, "checking the vault before a task creation failed");
            Ok(())
        }
    }
}

/// What the session supervision ledger says of a session, for its held
/// one-off credential (§3.1 rule 3, "Deletion").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObligationStanding {
    /// A managed obligation that is not terminal: the session may still be
    /// recovered, and its recovery reads the key.
    Open,
    /// A managed obligation committed terminal (SS-2): nothing will read the
    /// key again.
    Terminal,
    /// No managed obligation: no row (a session that never launched), or a
    /// `legacy_unmanaged` / `legacy_terminal` record, which supervises
    /// nothing. The specification does not say when such a session's entry
    /// goes (operator question, milestone M4 deliverable 10);
    /// [`credential_has_ended`] keeps the status-based deletion for it.
    Unmanaged,
}

impl ObligationStanding {
    /// The standing of `obligation`, the session's ledger row if it has one.
    pub fn of(obligation: Option<&ah_local_db::SessionObligation>) -> Self {
        match obligation {
            Some(obligation)
                if obligation.management_mode == ah_local_db::ObligationManagementMode::Managed =>
            {
                if obligation.desired_progress() == ah_domain_types::DesiredProgress::Terminal {
                    Self::Terminal
                } else {
                    Self::Open
                }
            }
            _ => Self::Unmanaged,
        }
    }
}

/// Reads a session's [`ObligationStanding`] from the supervision ledger.
#[async_trait::async_trait]
pub trait ObligationLedger: Send + Sync {
    /// The standing of `session_id`'s obligation.
    ///
    /// # Errors
    ///
    /// When the ledger cannot be read; the caller then keeps the entry.
    async fn standing(&self, session_id: &str) -> Result<ObligationStanding, String>;
}

/// A shared ledger reader.
pub type SharedObligationLedger = Arc<dyn ObligationLedger>;

/// Whether a session in `status`, whose obligation stands as `standing`, no
/// longer needs its held credential (§3.1 rule 3, "Deletion"): its obligation
/// is terminal. A session that is removed loses it regardless, which the
/// callers decide before asking.
///
/// Two cases keep the deletion they had before the operator's decision of
/// 2026-12-10, because the specification does not settle them (operator
/// questions, milestone M4 deliverable 10):
/// - an [`ObligationStanding::Unmanaged`] session's entry goes when its
///   status is `Completed`, `Failed` or `Cancelled`
///   ([`status_ends_the_credential`]);
/// - a `Completed` status deletes it even while the obligation is open. The
///   decision names only `Failed` and `Cancelled` as statuses that do not
///   delete it.
pub fn credential_has_ended(
    status: &ah_rest_api_contract::SessionStatus,
    standing: ObligationStanding,
) -> bool {
    match standing {
        ObligationStanding::Terminal => true,
        ObligationStanding::Open => {
            matches!(status, ah_rest_api_contract::SessionStatus::Completed)
        }
        ObligationStanding::Unmanaged => status_ends_the_credential(status),
    }
}

/// [`credential_has_ended`] for a status alone, when it decides without the
/// ledger: `Some(true)` for `Completed`, `Some(false)` for a status that
/// deletes nothing whatever the obligation; `None` for `Failed` and
/// `Cancelled`, which delete the entry only when the session has no open
/// obligation.
pub fn status_alone_decides(status: &ah_rest_api_contract::SessionStatus) -> Option<bool> {
    use ah_rest_api_contract::SessionStatus;
    match status {
        SessionStatus::Completed => Some(true),
        SessionStatus::Failed | SessionStatus::Cancelled => None,
        _ => Some(false),
    }
}

/// The lifecycle journal's observer that forgets a session's held credential
/// when the session is removed, or when a status it reaches ends the
/// credential ([`credential_has_ended`]).
///
/// The journal calls it synchronously under its lock, so it reads no database
/// there: a removal and a `Completed` status remove the entry at once (a file
/// removal, no unlock), and a `Failed` or `Cancelled` status, whose verdict
/// depends on the obligation, is settled by a task it spawns, which reads the
/// ledger and keeps the entry while the obligation is open. Without a
/// runtime, or without a ledger to read, that verdict is left to the start-up
/// sweep and the entry is kept. A failure is logged without the secret, and
/// the start-up sweep retries it.
pub fn forget_on_lifecycle_event(
    credentials: &SharedSessionCredentials,
    ledger: Option<&SharedObligationLedger>,
    event: &ah_rest_api_contract::SessionLifecycleEvent,
) {
    let removed = matches!(
        event.kind,
        ah_rest_api_contract::SessionLifecycleKind::SessionRemoved
    );
    match (removed, status_alone_decides(&event.status)) {
        (true, _) | (false, Some(true)) => forget_logged(credentials.as_ref(), &event.session_id),
        (false, Some(false)) => {}
        (false, None) => {
            let (Some(ledger), Ok(runtime)) = (ledger, tokio::runtime::Handle::try_current())
            else {
                return;
            };
            let credentials = Arc::clone(credentials);
            let ledger = Arc::clone(ledger);
            let session_id = event.session_id.clone();
            let status = event.status.clone();
            runtime.spawn(async move {
                forget_if_ended(credentials, ledger.as_ref(), session_id, status).await;
            });
        }
    }
}

/// Remove `session_id`'s held credential if it holds one and its obligation
/// says it has ended at `status` ([`credential_has_ended`]); keep it when the
/// ledger cannot be read.
async fn forget_if_ended(
    credentials: SharedSessionCredentials,
    ledger: &dyn ObligationLedger,
    session_id: String,
    status: ah_rest_api_contract::SessionStatus,
) {
    // A listing, no unlock: most sessions hold no one-off key, and they cost
    // no ledger read.
    let listing = Arc::clone(&credentials);
    let id = session_id.clone();
    match tokio::task::spawn_blocking(move || listing.holds(&id)).await {
        Ok(Ok(true)) => {}
        Ok(Ok(false)) => return,
        Ok(Err(reason)) => {
            tracing::warn!(%session_id, %reason, "could not tell whether the session holds an LLM credential");
            return;
        }
        Err(error) => {
            tracing::warn!(%session_id, %error, "listing the vault's session credentials failed");
            return;
        }
    }
    let standing = match ledger.standing(&session_id).await {
        Ok(standing) => standing,
        Err(reason) => {
            tracing::warn!(
                %session_id,
                %reason,
                "the session's obligation could not be read; its LLM credential is kept"
            );
            return;
        }
    };
    if !credential_has_ended(&status, standing) {
        return;
    }
    let id = session_id.clone();
    if let Err(error) =
        tokio::task::spawn_blocking(move || forget_logged(credentials.as_ref(), &id)).await
    {
        tracing::warn!(%session_id, %error, "removing the session's LLM credential failed");
    }
}

/// Remove `session_id`'s held credential, logging a failure without the
/// secret.
pub fn forget_logged(credentials: &dyn SessionCredentials, session_id: &str) {
    if let Err(reason) = credentials.remove(session_id) {
        tracing::warn!(
            %session_id,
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

    fn check_unlocks(&self) -> Result<(), StoreFailure> {
        let mut vault = self.unlocked()?;
        vault.lock();
        Ok(())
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

/// Whether a session in `status` has ended for good by its status alone:
/// completed, failed (a launch refused before it started included) or
/// cancelled. `Stopped` and `Paused` are Dormant and resumable, so their
/// credential is kept. It decides only for a session with no managed
/// obligation ([`credential_has_ended`]).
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
        let recorded = Arc::new(Recorded::default());
        let credentials: SharedSessionCredentials = recorded.clone();
        for status in [
            ah_rest_api_contract::SessionStatus::Queued,
            ah_rest_api_contract::SessionStatus::Running,
            ah_rest_api_contract::SessionStatus::Paused,
        ] {
            forget_on_lifecycle_event(
                &credentials,
                None,
                &event(
                    ah_rest_api_contract::SessionLifecycleKind::SessionStatusChanged,
                    status,
                ),
            );
        }
        assert!(recorded.0.lock().expect("removals").is_empty());
        forget_on_lifecycle_event(
            &credentials,
            None,
            &event(
                ah_rest_api_contract::SessionLifecycleKind::SessionCompleted,
                ah_rest_api_contract::SessionStatus::Completed,
            ),
        );
        assert_eq!(
            *recorded.0.lock().expect("removals"),
            vec!["s-1".to_string()]
        );
    }

    /// §3.1 rule 3, "Deletion" (operator decision 2026-12-10): the entry
    /// goes when the obligation is terminal, never at `Failed` or
    /// `Cancelled` while it is open. The cases the specification leaves open
    /// keep the status-based deletion (a session with no managed obligation,
    /// and `Completed`).
    #[test]
    fn the_obligation_decides_when_the_credential_ends() {
        use ah_rest_api_contract::SessionStatus;
        for status in [SessionStatus::Failed, SessionStatus::Cancelled] {
            assert!(
                !credential_has_ended(&status, ObligationStanding::Open),
                "{status:?}"
            );
            assert!(
                credential_has_ended(&status, ObligationStanding::Terminal),
                "{status:?}"
            );
            assert!(
                credential_has_ended(&status, ObligationStanding::Unmanaged),
                "{status:?}"
            );
            assert_eq!(status_alone_decides(&status), None, "{status:?}");
        }
        for status in [
            SessionStatus::Running,
            SessionStatus::Stopped,
            SessionStatus::Paused,
        ] {
            assert!(
                !credential_has_ended(&status, ObligationStanding::Open),
                "{status:?}"
            );
            assert!(
                !credential_has_ended(&status, ObligationStanding::Unmanaged),
                "{status:?}"
            );
            assert!(
                credential_has_ended(&status, ObligationStanding::Terminal),
                "{status:?}"
            );
            assert_eq!(status_alone_decides(&status), Some(false), "{status:?}");
        }
        assert!(credential_has_ended(
            &SessionStatus::Completed,
            ObligationStanding::Open
        ));
        assert_eq!(status_alone_decides(&SessionStatus::Completed), Some(true));
    }
}
