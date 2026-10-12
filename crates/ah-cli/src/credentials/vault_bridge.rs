// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The bridge between the local **credential registry** and the **vault**.
//!
//! Two stores hold credentials on a device:
//!
//! - the registry that every consumer reads — `accounts.toml` plus
//!   `keys/{account}/{agent}.{json,enc}` (written by `ah credentials
//!   mint/add/import`, read by `ah credentials list` and by `ah agent start
//!   --account`);
//! - the vault's sealed objects — `vault/objects/<id>.json` — which are the only
//!   thing `ah credentials push/pull` (via `ah-vault-sync-client`) moves through
//!   the blind relay.
//!
//! Without this module nothing crossed between them: a minted token was never
//! sealed, so `push` uploaded nothing, and a pulled object was never written
//! back into the registry, so the second device could not launch with it.
//!
//! - **Push side** — [`seal_account`] seals one registry entry as a
//!   [`RegistryVaultPayload`] under `object_id(account, agent)`; it is called
//!   right after `mint`/`add`/`import` store a credential, and
//!   [`reconcile_registry_into_vault`] runs it over the whole registry before a
//!   push so a credential refreshed locally since the last seal is uploaded.
//!   Sealing is content-addressed: an unchanged entry is not re-sealed, so the
//!   object version (and the relay's optimistic-concurrency counter) only moves
//!   when the credential really changed.
//! - **Pull side** — [`materialize_into_registry`] opens each pulled object,
//!   and creates or updates the registry entry, without clobbering a local entry
//!   that changed since the last sync unless the vault-sync conflict rules
//!   ([`ah_vault_sync_client::resolve`]) say the remote copy is fresher.
//!
//! Only personal agent-login objects (`acct_…`) whose plaintext is a
//! `ah-registry-credential/v1` envelope are materialized. Legacy raw payloads,
//! service secrets (`svc_…`), TOTP seeds and team-shared objects are left alone.

use std::collections::BTreeMap;
use std::io::IsTerminal as _;
use std::path::Path;

use ah_credentials::storage::{
    credential_file_path, load_registry, read_account_credentials, save_registry,
    write_account_credentials,
};
use ah_credentials::validation::validate_account_name;
use ah_credentials::{Account, AgentSoftware, CredentialsConfig, RegistryVaultPayload};
use ah_vault::{LocalObject, Vault, object_id};
use ah_vault_sync_client::{Candidate, Winner, resolve};
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::Serialize;

/// What a bridge pass did, per account (`name/agent` labels; no secrets).
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
pub struct BridgeReport {
    /// Registry entries newly sealed (or re-sealed because they changed).
    pub sealed: Vec<String>,
    /// Registry entries whose sealed object already matched.
    pub unchanged: Vec<String>,
    /// Pulled objects written into the registry.
    pub materialized: Vec<String>,
    /// Pulled objects not applied because the local entry is newer.
    pub kept_local: Vec<String>,
    /// Entries skipped, each with the reason.
    pub skipped: Vec<String>,
    /// Non-fatal advisories (e.g. a rotating OAuth credential was synced).
    pub warnings: Vec<String>,
}

impl BridgeReport {
    fn merge(&mut self, other: BridgeReport) {
        self.sealed.extend(other.sealed);
        self.unchanged.extend(other.unchanged);
        self.materialized.extend(other.materialized);
        self.kept_local.extend(other.kept_local);
        self.skipped.extend(other.skipped);
        self.warnings.extend(other.warnings);
    }
}

/// The outcome of sealing one registry entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SealOutcome {
    /// A new or changed object was sealed under this id.
    Sealed(String),
    /// The existing object already held this exact content.
    Unchanged(String),
}

/// The human label for an account in reports: `name/agent`.
pub fn account_label(name: &str, agent: &AgentSoftware) -> String {
    format!("{name}/{}", agent.cli_arg())
}

/// The vault object id a registry entry is sealed under. Single source of truth
/// for the `acct/{account}/{agent}` mapping on the CLI side.
pub fn registry_object_id(name: &str, agent: &AgentSoftware) -> String {
    object_id(name, agent.cli_arg())
}

/// The advisory shown when a rotating OAuth credential is sealed for sync.
pub fn rotating_credential_warning(label: &str) -> String {
    format!(
        "{label} is a rotating OAuth credential (it carries a refresh token): if two machines \
         use it concurrently, the first refresh can invalidate the other copy (refresh-token \
         reuse detection). Prefer a long-lived token where the provider offers one."
    )
}

/// Read a registry entry and build its envelope. `Err` carries a user-facing
/// skip reason (missing/undecryptable file), never secret material.
async fn registry_payload(
    config: &CredentialsConfig,
    account: &Account,
    passphrase: Option<&str>,
) -> std::result::Result<RegistryVaultPayload, String> {
    let path = credential_file_path(config, &account.name, &account.agent, account.encrypted)
        .map_err(|e| format!("cannot resolve credential path: {e}"))?;
    if account.encrypted && passphrase.is_none() {
        return Err("encrypted at rest and no passphrase is available to read it".to_string());
    }
    let credential = read_account_credentials(config, account, passphrase).await.map_err(|e| {
        if account.encrypted {
            format!(
                "cannot decrypt {} with the vault passphrase ({e}); seal it by re-running \
                 `ah credentials push` with the registry passphrase",
                path.display()
            )
        } else {
            format!("cannot read {}: {e}", path.display())
        }
    })?;
    Ok(RegistryVaultPayload::from_account(
        account,
        credential,
        file_mtime(&path),
    ))
}

/// A file's mtime as UTC, when the platform reports one.
fn file_mtime(path: &Path) -> Option<DateTime<Utc>> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    Some(DateTime::<Utc>::from(modified))
}

/// Open the personal object `id` and parse it as a registry envelope.
/// `Ok(None)` when the object is absent, shared, or not an envelope.
fn open_payload(vault: &mut Vault, id: &str) -> Result<Option<RegistryVaultPayload>> {
    let Some(LocalObject::Personal(object)) = vault.read_object(id)? else {
        return Ok(None);
    };
    let plaintext = vault.open_sealed_object(&object).with_context(|| {
        format!("open vault object {id} (is this device enrolled in the same vault?)")
    })?;
    Ok(RegistryVaultPayload::parse(&plaintext))
}

/// Seal `payload` under its object id unless the existing object already holds
/// the same content. Requires an unlocked vault.
fn seal_payload(vault: &mut Vault, payload: &RegistryVaultPayload) -> Result<SealOutcome> {
    let id = registry_object_id(&payload.account.name, &payload.account.agent);
    if let Some(existing) = open_payload(vault, &id)? {
        if existing.same_content(payload) {
            return Ok(SealOutcome::Unchanged(id));
        }
    }
    let bytes = payload.to_bytes()?;
    let sealed = vault
        .seal_registry_credential(
            &payload.account.name,
            payload.account.agent.cli_arg(),
            &bytes,
        )
        .context("seal registry credential into the vault")?;
    Ok(SealOutcome::Sealed(sealed))
}

/// Seal one registry entry into the (unlocked) vault. `passphrase` decrypts an
/// encrypted-at-rest entry.
pub async fn seal_account(
    vault: &mut Vault,
    config: &CredentialsConfig,
    account: &Account,
    passphrase: Option<&str>,
) -> Result<SealOutcome> {
    let payload = registry_payload(config, account, passphrase)
        .await
        .map_err(|reason| anyhow::anyhow!("{reason}"))?;
    seal_payload(vault, &payload)
}

/// Seal every registry entry that has no up-to-date object, before a push.
///
/// Rotating OAuth credentials (see [`RegistryVaultPayload::is_rotating`]) are
/// only re-sealed when an object for them **already exists** — i.e. the user
/// opted that account into sync by minting/adding/importing it with a vault, or
/// by passing `include_rotating`. Fanning a rotating token out to every device
/// silently would break it the first time two devices refresh.
pub async fn reconcile_registry_into_vault(
    vault: &mut Vault,
    config: &CredentialsConfig,
    passphrase: Option<&str>,
    include_rotating: bool,
) -> Result<BridgeReport> {
    let mut report = BridgeReport::default();
    let registry = load_registry(config).await.context("load the credential registry")?;
    for account in &registry.accounts {
        let label = account_label(&account.name, &account.agent);
        let path = credential_file_path(config, &account.name, &account.agent, account.encrypted);
        match path {
            Ok(path) if path.is_file() => {}
            _ => {
                report.skipped.push(format!("{label}: no credential file"));
                continue;
            }
        }
        let payload = match registry_payload(config, account, passphrase).await {
            Ok(payload) => payload,
            Err(reason) => {
                report.skipped.push(format!("{label}: {reason}"));
                continue;
            }
        };
        let id = registry_object_id(&account.name, &account.agent);
        if payload.is_rotating() && !include_rotating && vault.read_object(&id)?.is_none() {
            report.skipped.push(format!(
                "{label}: rotating OAuth credential not yet opted into sync \
                 (pass --include-rotating to seal it)"
            ));
            continue;
        }
        match seal_payload(vault, &payload)? {
            SealOutcome::Sealed(_) => {
                if payload.is_rotating() {
                    report.warnings.push(rotating_credential_warning(&label));
                }
                report.sealed.push(label);
            }
            SealOutcome::Unchanged(_) => report.unchanged.push(label),
        }
    }
    Ok(report)
}

/// Snapshot the decrypted envelopes of every personal agent-login object, taken
/// right before a pull. [`materialize_into_registry`] uses it to tell "the local
/// entry still equals what we last synced" (safe to replace) from "the local
/// entry changed since" (needs the freshness rules).
pub fn snapshot_registry_objects(
    vault: &mut Vault,
) -> Result<BTreeMap<String, RegistryVaultPayload>> {
    let mut snapshot = BTreeMap::new();
    let ids: Vec<String> = vault
        .read_sync_state()?
        .objects
        .keys()
        .filter(|id| id.starts_with("acct_"))
        .cloned()
        .collect();
    for id in ids {
        // A snapshot is best-effort context: an object that cannot be opened
        // simply has no "previous" content, which only makes materialization
        // more conservative.
        if let Ok(Some(payload)) = open_payload(vault, &id) {
            snapshot.insert(id, payload);
        }
    }
    Ok(snapshot)
}

/// Write `payload`'s credential into the registry as `account` (creating or
/// replacing the key file) and persist the account entry.
async fn write_registry_entry(
    config: &CredentialsConfig,
    account: Account,
    payload: &RegistryVaultPayload,
    passphrase: Option<&str>,
) -> Result<()> {
    let kdf = if account.encrypted {
        Some(config.kdf_params()?)
    } else {
        None
    };
    // Key file first, registry second: a crash in between leaves an orphan key
    // file (harmless, overwritten next time) rather than a registry entry that
    // points at nothing.
    write_account_credentials(config, &account, &payload.credential, passphrase, kdf)
        .await
        .context("write materialized credential")?;
    let mut registry = load_registry(config).await.context("load the credential registry")?;
    registry
        .accounts
        .retain(|a| !(a.name == account.name && a.agent == account.agent));
    registry.accounts.push(account);
    save_registry(config, &registry).await.context("save the credential registry")?;
    Ok(())
}

/// Materialize the pulled objects `ids` into the registry.
///
/// Per object (only `acct_…` personal envelopes):
///
/// 1. no local entry → create it (aliases already taken locally are dropped);
/// 2. local entry has the same content → nothing to do;
/// 3. local entry equals the pre-pull `previous` snapshot → the local copy did
///    not change since the last sync, so the pulled copy replaces it;
/// 4. otherwise both sides changed → [`ah_vault_sync_client::resolve`]
///    (`last_refresh` → expiry → mtime) decides; a fresher local entry is kept
///    and will be re-sealed and pushed by the next `push`.
///
/// `passphrase` (the vault passphrase) reads and writes encrypted-at-rest
/// entries; without it such entries are skipped, never overwritten blindly.
pub async fn materialize_into_registry(
    vault: &mut Vault,
    config: &CredentialsConfig,
    ids: &[String],
    previous: &BTreeMap<String, RegistryVaultPayload>,
    passphrase: Option<&str>,
) -> Result<BridgeReport> {
    let mut report = BridgeReport::default();
    for id in ids.iter().filter(|id| id.starts_with("acct_")) {
        let one = materialize_one(vault, config, id, previous.get(id), passphrase).await?;
        report.merge(one);
    }
    Ok(report)
}

async fn materialize_one(
    vault: &mut Vault,
    config: &CredentialsConfig,
    id: &str,
    previous: Option<&RegistryVaultPayload>,
    passphrase: Option<&str>,
) -> Result<BridgeReport> {
    let mut report = BridgeReport::default();
    let remote = match open_payload(vault, id) {
        Ok(Some(payload)) => payload,
        Ok(None) => {
            report.skipped.push(format!(
                "{id}: not a registry credential envelope (legacy or non-account object)"
            ));
            return Ok(report);
        }
        Err(e) => {
            report.skipped.push(format!("{id}: {e:#}"));
            return Ok(report);
        }
    };
    let meta = &remote.account;
    let label = account_label(&meta.name, &meta.agent);

    // The envelope must belong under the id it was delivered as; otherwise a
    // relay (or a buggy writer) could plant one account's object under
    // another's id and have it materialize as that account.
    if registry_object_id(&meta.name, &meta.agent) != id {
        report.skipped.push(format!(
            "{id}: envelope names {label}, which does not map to this object id"
        ));
        return Ok(report);
    }
    if let Err(e) = validate_account_name(&meta.name) {
        report.skipped.push(format!("{label}: invalid account name ({e})"));
        return Ok(report);
    }

    let registry = load_registry(config).await.context("load the credential registry")?;
    let local = registry.find_account_by_name_and_agent(&meta.name, &meta.agent).cloned();

    let Some(local) = local else {
        // New account on this device.
        let mut account = remote.to_account();
        let taken: Vec<String> = account
            .aliases
            .iter()
            .filter(|alias| registry.is_identifier_taken(alias))
            .cloned()
            .collect();
        if !taken.is_empty() {
            account.aliases.retain(|alias| !taken.contains(alias));
            report.warnings.push(format!(
                "{label}: dropped aliases already used on this device: {}",
                taken.join(", ")
            ));
        }
        if account.encrypted && passphrase.is_none() {
            report.skipped.push(format!(
                "{label}: origin stores it encrypted at rest and no vault passphrase is available"
            ));
            return Ok(report);
        }
        write_registry_entry(config, account, &remote, passphrase).await?;
        if remote.is_rotating() {
            report.warnings.push(rotating_credential_warning(&label));
        }
        report.materialized.push(label);
        return Ok(report);
    };

    let local_payload = match registry_payload(config, &local, passphrase).await {
        Ok(payload) => Some(payload),
        // The local key file is missing/unreadable: the registry entry is
        // stale, so the pulled credential repairs it.
        Err(_) if !local_key_file_present(config, &local) => None,
        Err(reason) => {
            report.skipped.push(format!("{label}: {reason}"));
            return Ok(report);
        }
    };

    if let Some(local_payload) = &local_payload {
        if local_payload.same_content(&remote) {
            report.unchanged.push(label);
            return Ok(report);
        }
        let local_unchanged_since_sync =
            previous.map(|prev| prev.same_content(local_payload)).unwrap_or(false);
        if !local_unchanged_since_sync {
            let local_bytes = local_payload.to_bytes()?;
            let remote_bytes = remote.to_bytes()?;
            let local_path =
                credential_file_path(config, &local.name, &local.agent, local.encrypted)?;
            let local_cand =
                Candidate::new(local_bytes, file_mtime(&local_path).map(|t| t.timestamp()));
            let remote_cand = Candidate::new(remote_bytes, None);
            if resolve(&local_cand, &remote_cand) == Winner::Local {
                report.kept_local.push(label);
                return Ok(report);
            }
        }
    }

    // Apply the pulled copy onto the existing entry. The local at-rest
    // encryption choice is kept (it is this device's policy); identity-level
    // metadata follows the origin.
    let mut account = local.clone();
    if account.encrypted && passphrase.is_none() {
        report.skipped.push(format!(
            "{label}: local entry is encrypted at rest and no vault passphrase is available"
        ));
        return Ok(report);
    }
    if remote.account.credential_kind.is_some() {
        account.credential_kind = remote.account.credential_kind;
    }
    account.status = remote.account.status.clone();
    for alias in &remote.account.aliases {
        let owned_elsewhere = registry
            .accounts
            .iter()
            .any(|a| !(a.name == local.name && a.agent == local.agent) && a.has_alias(alias));
        if !account.has_alias(alias) && !owned_elsewhere && alias != &account.name {
            account.add_alias(alias.clone());
        }
    }
    write_registry_entry(config, account, &remote, passphrase).await?;
    if remote.is_rotating() {
        report.warnings.push(rotating_credential_warning(&label));
    }
    report.materialized.push(label);
    Ok(report)
}

fn local_key_file_present(config: &CredentialsConfig, account: &Account) -> bool {
    credential_file_path(config, &account.name, &account.agent, account.encrypted)
        .map(|p| p.is_file())
        .unwrap_or(false)
}

/// The vault passphrase without blocking a non-interactive caller: explicit
/// flag → `AH_VAULT_PASSPHRASE` → an interactive prompt **only** when stdin is
/// a terminal. `None` means "no passphrase obtainable right now".
pub fn resolve_optional_vault_passphrase(provided: Option<String>) -> Result<Option<String>> {
    if let Some(p) = provided.filter(|p| !p.is_empty()) {
        return Ok(Some(p));
    }
    if let Ok(v) = std::env::var("AH_VAULT_PASSPHRASE") {
        if !v.is_empty() {
            return Ok(Some(v));
        }
    }
    if !std::io::stdin().is_terminal() {
        return Ok(None);
    }
    let pass = crate::credentials::commands::resolve_vault_passphrase(None)?;
    Ok((!pass.is_empty()).then_some(pass))
}

/// Why a credential that was just stored was (or was not) sealed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SealAfterStore {
    /// Sealed (or already up to date) under this object id.
    Sealed(String),
    /// No vault exists on this device (`ah credentials init` creates one).
    NoVault,
    /// A vault exists but could not be unlocked / sealed; the reason says why.
    NotSealed(String),
}

/// Seal a registry entry that `mint`/`add`/`import` just stored, if this device
/// has a vault. Never fails the store itself: the credential is already safely
/// in the registry, and the next `ah credentials push` reconciles anything that
/// could not be sealed here.
///
/// `vault_passphrase` unlocks the vault; `registry_passphrase` decrypts the
/// entry when it is encrypted at rest (defaults to the vault passphrase).
pub async fn seal_after_store(
    config: &CredentialsConfig,
    account_name: &str,
    agent: &AgentSoftware,
    vault_passphrase: Option<String>,
    registry_passphrase: Option<&str>,
) -> SealAfterStore {
    let credentials_dir = match config.storage_dir() {
        Ok(dir) => dir,
        Err(e) => return SealAfterStore::NotSealed(format!("resolve credentials dir: {e}")),
    };
    let mut vault = Vault::open(&credentials_dir);
    if !vault.is_initialized() {
        return SealAfterStore::NoVault;
    }
    let passphrase = match resolve_optional_vault_passphrase(vault_passphrase) {
        Ok(Some(p)) => p,
        Ok(None) => {
            return SealAfterStore::NotSealed(
                "vault is locked (pass --vault-passphrase or set AH_VAULT_PASSPHRASE)".to_string(),
            );
        }
        Err(e) => return SealAfterStore::NotSealed(format!("{e:#}")),
    };
    if let Err(e) = vault.unlock(&passphrase) {
        return SealAfterStore::NotSealed(format!("unlock vault: {e}"));
    }
    let registry = match load_registry(config).await {
        Ok(registry) => registry,
        Err(e) => return SealAfterStore::NotSealed(format!("load registry: {e}")),
    };
    let Some(account) = registry.find_account_by_name_and_agent(account_name, agent).cloned()
    else {
        return SealAfterStore::NotSealed(format!(
            "{} is not in the registry",
            account_label(account_name, agent)
        ));
    };
    let registry_pass = registry_passphrase.unwrap_or(&passphrase);
    let outcome = seal_account(&mut vault, config, &account, Some(registry_pass)).await;
    vault.lock();
    match outcome {
        Ok(SealOutcome::Sealed(id) | SealOutcome::Unchanged(id)) => SealAfterStore::Sealed(id),
        Err(e) => SealAfterStore::NotSealed(format!("{e:#}")),
    }
}

/// Render a [`SealAfterStore`] as the one-line note mint/add/import show on
/// stderr.
pub fn seal_after_store_note(outcome: &SealAfterStore) -> String {
    match outcome {
        SealAfterStore::Sealed(id) => format!(
            "Sealed into the vault as object {id}; `ah credentials push --server <name>` uploads it."
        ),
        SealAfterStore::NoVault => "No vault on this device, so the credential was not sealed for \
             sync. Run `ah credentials init` and then `ah credentials push` to sync it."
            .to_string(),
        SealAfterStore::NotSealed(reason) => format!(
            "Stored, but not sealed into the vault ({reason}). `ah credentials push` seals it later."
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_credentials::test_utils::TestLog;
    use ah_credentials::types::AccountRegistry as RegistryFile;
    use ah_credentials::{CredentialKind, RegistryVaultPayload};
    use serde_json::{Value, json};

    const PASS: &str = "bridge-test-passphrase";

    /// One simulated device: its own credentials dir (registry + vault).
    struct Device {
        _dir: tempfile::TempDir,
        config: CredentialsConfig,
    }

    impl Device {
        fn new() -> Self {
            let dir = tempfile::tempdir().expect("tempdir");
            let config = CredentialsConfig {
                storage_path: Some(dir.path().join("credentials")),
                ..CredentialsConfig::default()
            };
            Self { _dir: dir, config }
        }

        fn dir(&self) -> std::path::PathBuf {
            self.config.storage_dir().expect("storage dir")
        }

        fn vault(&self) -> Vault {
            let mut vault = Vault::open(self.dir());
            vault.unlock(PASS).expect("unlock");
            vault
        }

        async fn store(&self, account: &Account, credential: &Value) {
            let pass = account.encrypted.then_some(PASS);
            let kdf = account.encrypted.then(|| self.config.kdf_params().expect("kdf"));
            write_account_credentials(&self.config, account, credential, pass, kdf)
                .await
                .expect("write credential");
            let mut registry = load_registry(&self.config).await.expect("load");
            registry
                .accounts
                .retain(|a| !(a.name == account.name && a.agent == account.agent));
            registry.accounts.push(account.clone());
            save_registry(&self.config, &registry).await.expect("save");
        }

        async fn registry(&self) -> RegistryFile {
            load_registry(&self.config).await.expect("load registry")
        }

        async fn credential(&self, name: &str, agent: AgentSoftware) -> Value {
            let registry = self.registry().await;
            let account = registry.find_account_by_name_and_agent(name, &agent).expect("account");
            read_account_credentials(&self.config, account, Some(PASS)).await.expect("read")
        }
    }

    /// Device A creates the vault; device B shares its wrapped UMK — the
    /// same-UMK second-device state the vault_sync e2e uses.
    fn two_devices() -> (Device, Device) {
        let a = Device::new();
        let b = Device::new();
        Vault::open(a.dir()).create(PASS).expect("create vault");
        let vault_b = b.dir().join("vault");
        std::fs::create_dir_all(&vault_b).expect("mkdir");
        std::fs::copy(a.dir().join("vault/umk.json"), vault_b.join("umk.json")).expect("copy umk");
        (a, b)
    }

    /// What a pull does to device B: install A's sealed object verbatim.
    fn transfer(from: &Device, to: &Device, id: &str) {
        let object = Vault::open(from.dir())
            .read_sealed_object(id)
            .expect("read")
            .expect("object exists");
        let version = Vault::open(from.dir())
            .read_sync_state()
            .expect("state")
            .get(id)
            .map(|s| s.version)
            .unwrap_or(1);
        Vault::open(to.dir()).write_sealed_object(&object, version).expect("install");
    }

    fn setup_token_account() -> (Account, Value) {
        let mut account = Account::new("work".to_string(), AgentSoftware::Claude);
        account.add_alias("w".to_string());
        account.credential_kind = Some(CredentialKind::LongLivedIssuedToken);
        let credential = json!({
            "CLAUDE_CODE_OAUTH_TOKEN": "sk-ant-oat01-bridge-test",
            "token_kind": "setup-token",
            "expires_at": "2027-10-12T00:00:00Z",
        });
        (account, credential)
    }

    #[tokio::test]
    async fn sealed_registry_entry_materializes_on_a_second_device() {
        let log = TestLog::new("vault_bridge_round_trip");
        let (a, b) = two_devices();
        let (account, credential) = setup_token_account();
        a.store(&account, &credential).await;

        let mut vault_a = a.vault();
        let id = match seal_account(&mut vault_a, &a.config, &account, None).await.unwrap() {
            SealOutcome::Sealed(id) => id,
            other => panic!("expected a seal, got {other:?}"),
        };
        assert_eq!(id, registry_object_id("work", &AgentSoftware::Claude));
        // Content-addressed: sealing the same entry again is a no-op and does
        // not bump the object version.
        let version = vault_a.read_sync_state().unwrap().get(&id).unwrap().version;
        assert_eq!(
            seal_account(&mut vault_a, &a.config, &account, None).await.unwrap(),
            SealOutcome::Unchanged(id.clone())
        );
        assert_eq!(
            vault_a.read_sync_state().unwrap().get(&id).unwrap().version,
            version
        );

        transfer(&a, &b, &id);
        let mut vault_b = b.vault();
        let report = materialize_into_registry(
            &mut vault_b,
            &b.config,
            std::slice::from_ref(&id),
            &BTreeMap::new(),
            Some(PASS),
        )
        .await
        .unwrap();
        log.append(format!("{report:?}"));
        assert_eq!(report.materialized, vec!["work/claude"]);

        let registry = b.registry().await;
        let recreated = registry
            .find_account_by_name_and_agent("work", &AgentSoftware::Claude)
            .expect("account recreated on device B");
        assert_eq!(recreated.aliases, vec!["w"]);
        assert_eq!(
            recreated.credential_kind,
            Some(CredentialKind::LongLivedIssuedToken)
        );
        assert!(!recreated.encrypted);
        assert_eq!(
            b.credential("work", AgentSoftware::Claude).await,
            credential
        );

        // A second materialize of the same object is a no-op.
        let again = materialize_into_registry(
            &mut vault_b,
            &b.config,
            std::slice::from_ref(&id),
            &BTreeMap::new(),
            Some(PASS),
        )
        .await
        .unwrap();
        assert_eq!(again.unchanged, vec!["work/claude"]);
        assert!(again.materialized.is_empty());
    }

    #[tokio::test]
    async fn encrypted_at_rest_preference_round_trips() {
        let _log = TestLog::new("vault_bridge_encrypted");
        let (a, b) = two_devices();
        let (mut account, credential) = setup_token_account();
        account.encrypted = true;
        a.store(&account, &credential).await;

        let mut vault_a = a.vault();
        // Without a passphrase the encrypted entry cannot be read, so the
        // reconcile skips it rather than sealing ciphertext.
        let locked = reconcile_registry_into_vault(&mut vault_a, &a.config, None, false)
            .await
            .unwrap();
        assert!(locked.sealed.is_empty());
        assert_eq!(locked.skipped.len(), 1, "{locked:?}");

        let report = reconcile_registry_into_vault(&mut vault_a, &a.config, Some(PASS), false)
            .await
            .unwrap();
        assert_eq!(report.sealed, vec!["work/claude"]);

        let id = registry_object_id("work", &AgentSoftware::Claude);
        // The sealed plaintext is the decrypted canonical JSON, so any device
        // holding the UMK can use it.
        let sealed = RegistryVaultPayload::parse(&vault_a.open_object(&id).unwrap()).unwrap();
        assert_eq!(sealed.credential, credential);
        assert!(sealed.account.encrypted);

        transfer(&a, &b, &id);
        let mut vault_b = b.vault();
        materialize_into_registry(&mut vault_b, &b.config, &[id], &BTreeMap::new(), Some(PASS))
            .await
            .unwrap();
        let registry = b.registry().await;
        let recreated =
            registry.find_account_by_name_and_agent("work", &AgentSoftware::Claude).unwrap();
        assert!(
            recreated.encrypted,
            "device B keeps the origin's at-rest encryption"
        );
        assert!(
            credential_file_path(&b.config, "work", &AgentSoftware::Claude, true)
                .unwrap()
                .is_file()
        );
        assert_eq!(
            b.credential("work", AgentSoftware::Claude).await,
            credential
        );
    }

    fn codex_credential(token: &str, last_refresh: &str) -> Value {
        json!({
            "tokens": {"access_token": token, "refresh_token": format!("rt-{token}")},
            "last_refresh": last_refresh,
        })
    }

    #[tokio::test]
    async fn a_newer_local_entry_is_not_clobbered_by_an_older_pull() {
        let log = TestLog::new("vault_bridge_conflict");
        let (a, b) = two_devices();
        let account = Account::new("dev".to_string(), AgentSoftware::Codex);
        let id = registry_object_id("dev", &AgentSoftware::Codex);

        // Origin's copy was refreshed on Oct 1; device B refreshed its own copy
        // on Oct 5, independently.
        a.store(
            &account,
            &codex_credential("origin", "2026-10-01T00:00:00Z"),
        )
        .await;
        b.store(&account, &codex_credential("local", "2026-10-05T00:00:00Z")).await;
        let mut vault_a = a.vault();
        seal_account(&mut vault_a, &a.config, &account, None).await.unwrap();
        transfer(&a, &b, &id);

        let mut vault_b = b.vault();
        let report = materialize_into_registry(
            &mut vault_b,
            &b.config,
            std::slice::from_ref(&id),
            &BTreeMap::new(),
            None,
        )
        .await
        .unwrap();
        log.append(format!("older pull: {report:?}"));
        assert_eq!(report.kept_local, vec!["dev/codex"]);
        assert_eq!(
            b.credential("dev", AgentSoftware::Codex).await["tokens"]["access_token"],
            "local"
        );

        // The origin refreshes again (Oct 9): now the pulled copy is fresher.
        a.store(
            &account,
            &codex_credential("origin2", "2026-10-09T00:00:00Z"),
        )
        .await;
        seal_account(&mut vault_a, &a.config, &account, None).await.unwrap();
        transfer(&a, &b, &id);
        let report = materialize_into_registry(
            &mut vault_b,
            &b.config,
            std::slice::from_ref(&id),
            &BTreeMap::new(),
            None,
        )
        .await
        .unwrap();
        log.append(format!("newer pull: {report:?}"));
        assert_eq!(report.materialized, vec!["dev/codex"]);
        assert_eq!(
            b.credential("dev", AgentSoftware::Codex).await["tokens"]["access_token"],
            "origin2"
        );
        assert!(
            report.warnings.iter().any(|w| w.contains("rotating")),
            "a rotating credential sync is flagged"
        );
    }

    #[tokio::test]
    async fn an_untouched_local_entry_takes_the_pulled_copy() {
        let _log = TestLog::new("vault_bridge_untouched_local");
        let (a, b) = two_devices();
        let (account, _) = setup_token_account();
        let old = json!({"CLAUDE_CODE_OAUTH_TOKEN": "old", "token_kind": "setup-token"});
        let new = json!({"CLAUDE_CODE_OAUTH_TOKEN": "new", "token_kind": "setup-token"});
        let id = registry_object_id("work", &AgentSoftware::Claude);

        // B already materialized `old` from the last sync (so its pre-pull
        // snapshot is `old`); B's file is *newer* on disk than A's re-mint is
        // irrelevant — B did not change the credential, so the pull applies.
        a.store(&account, &old).await;
        let mut vault_a = a.vault();
        seal_account(&mut vault_a, &a.config, &account, None).await.unwrap();
        transfer(&a, &b, &id);
        let mut vault_b = b.vault();
        materialize_into_registry(
            &mut vault_b,
            &b.config,
            std::slice::from_ref(&id),
            &BTreeMap::new(),
            None,
        )
        .await
        .unwrap();

        a.store(&account, &new).await;
        seal_account(&mut vault_a, &a.config, &account, None).await.unwrap();
        let previous = snapshot_registry_objects(&mut vault_b).unwrap();
        assert!(previous.contains_key(&id));
        transfer(&a, &b, &id);
        // Make B's file look newest so only the snapshot rule can justify the
        // replacement.
        let b_path =
            credential_file_path(&b.config, "work", &AgentSoftware::Claude, false).unwrap();
        let future = std::time::SystemTime::now() + std::time::Duration::from_secs(3600);
        std::fs::File::options()
            .write(true)
            .open(&b_path)
            .unwrap()
            .set_modified(future)
            .unwrap();

        let report = materialize_into_registry(&mut vault_b, &b.config, &[id], &previous, None)
            .await
            .unwrap();
        assert_eq!(report.materialized, vec!["work/claude"], "{report:?}");
        assert_eq!(
            b.credential("work", AgentSoftware::Claude).await["CLAUDE_CODE_OAUTH_TOKEN"],
            "new"
        );
    }

    #[tokio::test]
    async fn reconcile_only_fans_out_rotating_credentials_after_opt_in() {
        let log = TestLog::new("vault_bridge_rotating_opt_in");
        let (a, _b) = two_devices();
        let imported = Account::new("personal".to_string(), AgentSoftware::Claude);
        a.store(
            &imported,
            &json!({"claudeAiOauth": {"accessToken": "a", "refreshToken": "r"}}),
        )
        .await;
        let (static_account, static_credential) = setup_token_account();
        a.store(&static_account, &static_credential).await;

        let mut vault = a.vault();
        let report =
            reconcile_registry_into_vault(&mut vault, &a.config, None, false).await.unwrap();
        log.append(format!("{report:?}"));
        assert_eq!(report.sealed, vec!["work/claude"]);
        assert!(report.skipped.iter().any(|s| s.starts_with("personal/claude: rotating")));

        let report =
            reconcile_registry_into_vault(&mut vault, &a.config, None, true).await.unwrap();
        assert_eq!(report.sealed, vec!["personal/claude"]);
        assert_eq!(report.unchanged, vec!["work/claude"]);
        assert_eq!(report.warnings.len(), 1);

        // Once an object exists the account is opted in: a later refresh is
        // re-sealed without the flag.
        a.store(
            &imported,
            &json!({"claudeAiOauth": {"accessToken": "a2", "refreshToken": "r2"}}),
        )
        .await;
        let report =
            reconcile_registry_into_vault(&mut vault, &a.config, None, false).await.unwrap();
        assert_eq!(report.sealed, vec!["personal/claude"]);
    }

    #[tokio::test]
    async fn legacy_and_misdirected_objects_are_never_materialized() {
        let _log = TestLog::new("vault_bridge_legacy");
        let (a, b) = two_devices();
        let mut vault_a = a.vault();
        // A legacy raw payload (pre-bridge objects) under a valid account id.
        vault_a
            .seal_registry_credential("legacy", "codex", br#"{"agent":"codex","auth":{}}"#)
            .unwrap();
        // An envelope for `work/claude` planted under another account's id.
        let (account, credential) = setup_token_account();
        let envelope = RegistryVaultPayload::from_account(&account, credential, None);
        vault_a
            .seal_registry_credential("victim", "claude", &envelope.to_bytes().unwrap())
            .unwrap();
        let legacy = registry_object_id("legacy", &AgentSoftware::Codex);
        let victim = registry_object_id("victim", &AgentSoftware::Claude);
        transfer(&a, &b, &legacy);
        transfer(&a, &b, &victim);

        let mut vault_b = b.vault();
        let report = materialize_into_registry(
            &mut vault_b,
            &b.config,
            &[legacy, victim, "svc_figma-pat_figma".to_string()],
            &BTreeMap::new(),
            None,
        )
        .await
        .unwrap();
        assert!(report.materialized.is_empty(), "{report:?}");
        assert_eq!(report.skipped.len(), 2, "{report:?}");
        assert!(b.registry().await.accounts.is_empty());
    }
}
