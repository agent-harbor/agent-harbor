// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The vault as the one registry of accounts and the credentials minted in
//! them (`specs/Vault-Account-Credentials.md`, VAR-AREQ1 and VAR-AREQ2 of
//! `specs/Credentials-Management.md`): moving the two-level model's objects
//! ([`ah_credentials::vault_account`]) between the local registry and the
//! vault.
//!
//! - **Publish** ([`publish`], run by `push` and `sync` before the upload):
//!   for every credential whose secret this device holds, its credential
//!   entry `cred/<name>/<agent>/<id>`, its status object
//!   `credstatus/<name>/<agent>/<id>` (non-reusable only) and the account
//!   entry `acct/<name>/<agent>` with its derived fields. A non-reusable
//!   credential's secret is never in any of them (decisions Q59-Q61, Q83):
//!   the account entry keeps the holder-tombstone shape older releases read,
//!   with a compatibility holder. A login held through a holder record (one
//!   written by hand or by adoption, Q80) is published as held by this
//!   device: that is the custodian's first sync of migration step 4 (Q91).
//! - **View** ([`refresh_view`], run after every pull and push): the local
//!   registry recomputed as a view of the vault (Q67), metadata entries
//!   included for accounts whose secrets are on other devices (Q68).
//! - **Pull** ([`apply_held_entry`]): what a pulled account entry of the new
//!   format does to a login this device stores under its name (Q76 per
//!   credential): kept when it is a credential of the account or a
//!   separate sign-in of the same identity, retired when it is a copy.
//! - **Merge** ([`EntryMerger`]): concurrent versions of an entry are merged
//!   per field group under a sealed revision, never rolled back (Q71, Q88).
//!
//! Seams for the later phases: claims, handovers and adoption still write
//! today's holder records and holder tombstones (the next publish upgrades
//! them in place); retire, remove and merge at both levels, minting into an
//! existing account and the limit view are not here yet.

use std::collections::BTreeSet;
use std::sync::Arc;

use ah_credentials::custody;
use ah_credentials::held::{self, this_host_device_id};
use ah_credentials::storage::{
    credential_file_path, load_registry, read_account_credentials, save_registry,
};
use ah_credentials::vault_account::{
    self as model, ACCOUNT_CREDENTIAL_FORMAT, AccountIdentity, CREDENTIAL_STATUS_FORMAT,
    CredentialAccountRef, CredentialEntry, CredentialEntryMeta, CredentialInfo, CredentialReuse,
    CredentialStatus, EntryState, HolderCustody, HolderServes, HolderStateReport, IdentitySource,
    LocalCredential, MergeStamp, MintedBy, SECRET_IN_ACCOUNT_ENTRY, StatusAccountRef,
    VaultSnapshot,
};
use ah_credentials::{
    Account, AccountStatus, AgentSoftware, CredentialKind, CredentialsConfig, HolderRecord,
    RegistryVaultPayload,
};
use ah_vault::{LocalObject, Vault};
use ah_vault_sync_client::{ConflictDecision, ObjectMerger, PullDecision};
use anyhow::{Context, Result, anyhow, bail};
use chrono::Utc;

use crate::credentials::vault_bridge::{self, BridgeReport};

// ---------------------------------------------------------------------------
// Reading the vault
// ---------------------------------------------------------------------------

/// Open every account, credential and status object of `vault` (which must
/// be unlocked). An object that does not open, or whose content names
/// another id than the one it is stored under (a planted object), is left
/// out.
pub fn read_snapshot(vault: &mut Vault) -> Result<VaultSnapshot> {
    let mut snapshot = VaultSnapshot::default();
    let ids: Vec<String> = vault.read_sync_state()?.objects.keys().cloned().collect();
    for id in ids {
        if id.starts_with("acct_") {
            if let Ok(Some(payload)) = vault_bridge::open_payload(vault, &id) {
                if vault_bridge::registry_object_id(&payload.account.name, &payload.account.agent)
                    == id
                {
                    snapshot.accounts.push(payload);
                }
            }
        } else if id.starts_with(ah_vault::CREDENTIAL_STATUS_PREFIX) {
            if let Some(status) =
                open_plaintext(vault, &id).and_then(|p| CredentialStatus::parse(&p))
            {
                if status.object_id() == id {
                    snapshot.statuses.push(status);
                }
            }
        } else if id.starts_with(ah_vault::CREDENTIAL_PREFIX) {
            if let Some(entry) = open_plaintext(vault, &id).and_then(|p| CredentialEntry::parse(&p))
            {
                if entry.object_id() == id {
                    snapshot.credentials.push(entry);
                }
            }
        }
    }
    Ok(snapshot)
}

/// The two-level model's view of one account: `payload` (its account
/// entry, already opened) and the credential entries of `vault` (unlocked)
/// that belong to it. Opens only that account's objects, so a per-object
/// caller (the registration a pull runs once per pulled object) does not
/// open the whole vault for each; a credential entry that does not open, or
/// names another id, is left out as in [`read_snapshot`].
pub fn read_account_snapshot(
    vault: &mut Vault,
    payload: &RegistryVaultPayload,
) -> Result<VaultSnapshot> {
    let name = &payload.account.name;
    let agent = payload.account.agent;
    let mut snapshot = VaultSnapshot {
        accounts: vec![payload.clone()],
        ..VaultSnapshot::default()
    };
    let ids: Vec<String> = vault
        .read_sync_state()?
        .objects
        .keys()
        .filter(|id| {
            id.starts_with(ah_vault::CREDENTIAL_PREFIX)
                && model::is_credential_object_of(id, name, agent)
        })
        .cloned()
        .collect();
    for id in ids {
        if let Some(entry) = open_plaintext(vault, &id).and_then(|p| CredentialEntry::parse(&p)) {
            if entry.object_id() == id {
                snapshot.credentials.push(entry);
            }
        }
    }
    Ok(snapshot)
}

/// Overlay `snapshot` with the relay's newer versions of the two-level
/// model's objects, read (never installed) through `client`: a publish then
/// writes over the vault's current state even when this device has not
/// pulled it yet, instead of starting a second generation of an account
/// another device already recorded. An object the relay serves that does
/// not open, or names another id, is ignored.
pub async fn overlay_relay(
    client: &ah_vault_sync_client::VaultSyncClient,
    vault: &mut Vault,
    snapshot: &mut VaultSnapshot,
) -> Result<()> {
    let listed = client
        .transport()
        .list_objects()
        .await
        .context("list the vault objects on the relay")?;
    let state = vault.read_sync_state()?;
    for summary in listed.objects {
        let id = summary.object_id;
        let wanted = id.starts_with("acct_")
            || id.starts_with(ah_vault::CREDENTIAL_PREFIX)
            || id.starts_with(ah_vault::CREDENTIAL_STATUS_PREFIX);
        let local_version = state.get(&id).map_or(0, |object| object.version);
        if !wanted || summary.version <= local_version as i64 {
            continue;
        }
        let Some(remote) = client.transport().get_object(&id).await? else {
            continue;
        };
        let Ok(ah_vault_sync_client::WireObject::Personal(object)) =
            ah_vault_sync_client::objectkind::decode(&remote.ciphertext)
        else {
            continue;
        };
        if object.id != id {
            continue;
        }
        let Ok(plaintext) = vault.open_sealed_object(&object) else {
            continue;
        };
        if id.starts_with("acct_") {
            if let Some(payload) = RegistryVaultPayload::parse(&plaintext).filter(|payload| {
                vault_bridge::registry_object_id(&payload.account.name, &payload.account.agent)
                    == id
            }) {
                snapshot.accounts.retain(|entry| {
                    vault_bridge::registry_object_id(&entry.account.name, &entry.account.agent)
                        != id
                });
                snapshot.accounts.push(payload);
            }
        } else if id.starts_with(ah_vault::CREDENTIAL_STATUS_PREFIX) {
            if let Some(status) =
                CredentialStatus::parse(&plaintext).filter(|status| status.object_id() == id)
            {
                snapshot.statuses.retain(|existing| existing.object_id() != id);
                snapshot.statuses.push(status);
            }
        } else if let Some(entry) =
            CredentialEntry::parse(&plaintext).filter(|entry| entry.object_id() == id)
        {
            snapshot.credentials.retain(|existing| existing.object_id() != id);
            snapshot.credentials.push(entry);
        }
    }
    Ok(())
}

/// The plaintext of the personal object `id`, if it opens.
fn open_plaintext(vault: &mut Vault, id: &str) -> Option<Vec<u8>> {
    match vault.read_object(id).ok()? {
        Some(LocalObject::Personal(object)) => vault.open_sealed_object(&object).ok(),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// The local view (Q67)
// ---------------------------------------------------------------------------

/// Recompute the local registry as a view of `vault` (unlocked): list every
/// account of the vault, metadata entries included, with its credentials.
/// Returns the metadata entries created and removed, as `agent:name`.
pub async fn refresh_view(
    vault: &mut Vault,
    config: &CredentialsConfig,
) -> Result<model::ProjectionReport> {
    refresh_view_of(vault, config, None).await
}

/// [`refresh_view`], or with `only = Some((name, agent))` the view of that
/// one account of the vault: its entry is listed, updated or unlisted as
/// the whole view would, from its own account, credential and status
/// objects, and no other entry of the registry is listed, unlisted or
/// given another account's vault state. `ah accounts enable --from-vault`
/// restores one account and touches no other
/// (`specs/Account-Onboarding.md` § Restore from the vault).
pub async fn refresh_view_of(
    vault: &mut Vault,
    config: &CredentialsConfig,
    only: Option<(&str, AgentSoftware)>,
) -> Result<model::ProjectionReport> {
    let mut snapshot = read_snapshot(vault)?;
    if let Some((name, agent)) = only {
        snapshot
            .accounts
            .retain(|entry| entry.account.name == name && entry.account.agent == agent);
        snapshot
            .credentials
            .retain(|entry| entry.account.name == name && entry.account.agent == agent);
        snapshot
            .statuses
            .retain(|status| status.account.name == name && status.account.agent == agent);
    }
    let mut registry = load_registry(config).await.context("load the credential registry")?;
    let before = registry.clone();
    let this_device = this_host_device_id(config);
    let report = model::project(&mut registry, &snapshot, this_device.as_deref(), Utc::now());
    if !same_registry(&before, &registry) {
        save_registry(config, &registry).await.context("save the credential registry")?;
    }
    Ok(report)
}

fn same_registry(
    a: &ah_credentials::types::AccountRegistry,
    b: &ah_credentials::types::AccountRegistry,
) -> bool {
    a.accounts == b.accounts
}

// ---------------------------------------------------------------------------
// Publishing this device's credentials
// ---------------------------------------------------------------------------

/// What this device is, for the entries it writes.
struct ThisDevice {
    id: String,
    name: Option<String>,
    /// Whether this store is the custodian (the store `serve-remote` serves).
    custodian: bool,
}

impl ThisDevice {
    fn read(vault: &Vault, config: &CredentialsConfig) -> Option<Self> {
        let id = this_host_device_id(config)?;
        let name = vault
            .read_devices()
            .ok()
            .and_then(|roster| roster.devices.into_iter().find(|device| device.id == id))
            .map(|device| device.name)
            .filter(|name| !name.trim().is_empty());
        let custodian =
            ah_credentials::proxy_store::proxy_store_device(config).as_deref() == Some(id.as_str());
        Some(Self {
            id,
            name,
            custodian,
        })
    }

    fn label(&self) -> String {
        self.name.clone().unwrap_or_else(|| self.id.clone())
    }

    fn stamp(&self) -> MergeStamp {
        MergeStamp {
            device: self.id.clone(),
            now: Utc::now(),
        }
    }
}

/// Seal `bytes` under `id` (a personal object under the UMK).
fn seal(vault: &mut Vault, id: &str, bytes: &[u8]) -> Result<()> {
    vault
        .seal_personal_with_id(id, bytes)
        .with_context(|| format!("seal the vault object {id}"))?;
    Ok(())
}

/// The relative key path of the login a registry entry stores before this
/// design (`keys/<name>/<agent>.json`).
fn legacy_key_path(account: &Account) -> String {
    format!("keys/{}/{}.json", account.name, account.agent.cli_arg())
}

/// The human label of an account in reports: `agent:name`.
fn label_of(name: &str, agent: AgentSoftware) -> String {
    format!("{}:{name}", agent.cli_arg())
}

/// A label for a new credential, unique among `taken`: `wanted`, else
/// `wanted-2`, `wanted-3`, ...
fn unique_label(wanted: &str, taken: &[&str]) -> String {
    if !taken.contains(&wanted) {
        return wanted.to_string();
    }
    (2..)
        .map(|n| format!("{wanted}-{n}"))
        .find(|candidate| !taken.contains(&candidate.as_str()))
        .expect("an unbounded range finds a free label")
}

/// The word a reusable credential is labelled with by default.
fn reusable_label(agent: AgentSoftware, payload: &serde_json::Value) -> &'static str {
    if ah_credentials::google_login::GoogleLogin::of(agent, payload).is_some() {
        return "google-oauth";
    }
    match payload.get("token_kind").and_then(serde_json::Value::as_str) {
        Some("setup-token") => "setup-token",
        _ => "api-key",
    }
}

/// What a publish pass is asked to do beyond selecting accounts.
#[derive(Clone, Copy, Default)]
pub struct PublishOptions<'a> {
    /// The relay: read before anything is written (so that a publish writes
    /// over the vault's current state), and the compare-and-set of a claim
    /// (Q69).
    pub relay: Option<&'a ah_vault_sync_client::VaultSyncClient>,
    /// The operator named the accounts (`push --account`): a copy sealed
    /// for every device by an older release is claimed explicitly, on the
    /// confirmation of Q69, where no custodian exists (Q91 step 7).
    pub explicit_claims: bool,
    /// How a credential this pass records for the first time was minted,
    /// when the caller knows (`adoption` from an adoption, `sign-in` or
    /// `import` from a custody taken by `add` or `import`). `None`: a login
    /// that existed before this design (`migration`, Q91).
    pub minted_by: Option<MintedBy>,
}

/// Publish the entries of every credential this device holds, for the
/// registry accounts `select` accepts (`push --account`). `vault` must be
/// unlocked; `passphrase` reads an entry encrypted at rest. A claim is
/// uploaded at once, against the version it read (Q69); everything else is
/// uploaded by the push that follows.
pub async fn publish(
    vault: &mut Vault,
    config: &CredentialsConfig,
    passphrase: Option<&str>,
    select: &(dyn Fn(&Account) -> bool + Sync),
    options: PublishOptions<'_>,
) -> Result<BridgeReport> {
    let mut report = BridgeReport::default();
    let Some(device) = ThisDevice::read(vault, config) else {
        // A store that is not a vault device cannot be a holder: it has no
        // device id to name.
        return Ok(report);
    };
    let mut snapshot = read_snapshot(vault)?;
    if let Some(client) = options.relay {
        if let Err(error) = overlay_relay(client, vault, &mut snapshot).await {
            // Without the relay's state, an account another device recorded
            // could be recorded a second time here: publish nothing now.
            report.warnings.push(format!(
                "the vault's accounts were not read from the relay ({error:#}); this device's \
                 credentials are recorded at the next push"
            ));
            return Ok(report);
        }
    }
    let mut registry = load_registry(config).await.context("load the credential registry")?;
    let mut changed_registry = false;
    let mut copies: Vec<(Account, HolderRecord, String)> = Vec::new();
    for index in 0..registry.accounts.len() {
        let account = registry.accounts[index].clone();
        if !select(&account)
            || account.is_metadata_entry()
            || account.status == AccountStatus::Retired
        {
            continue;
        }
        let held_here = held::is_held_by(&account, Some(&device.id));
        if account.holder.is_some() && !held_here {
            continue;
        }
        let present =
            credential_file_path(config, &account.name, &account.agent, account.encrypted)
                .is_ok_and(|path| path.is_file());
        if !present {
            // Q76: a credential the vault records as held here whose secret
            // is gone is reported `secret_missing` to every device; it is
            // never reassigned. An interrupted handover or intake explains a
            // missing key file, and its journal's recovery decides.
            if !key_file_present(config, &account) && !journaled(config, &account).await {
                if let Some(label) = report_missing_secret(vault, &mut snapshot, &device, &account)?
                {
                    report.warnings.push(format!(
                        "{}: credential {label} is held by this device, but its secret is \
                         missing; it is reported `{SECRET_MISSING}` and not served. A handover \
                         addressed here is taken by the next pull; otherwise sign in again \
                         (`ah credentials reauth`, or `remove` and `add`)",
                        label_of(&account.name, account.agent)
                    ));
                }
            }
            continue;
        }
        let Ok(payload) = read_account_credentials(config, &account, passphrase).await else {
            continue;
        };
        // Q76, "held by this device, present, but no holder record" (a
        // restored backup of the registry): the custodian's holder record
        // of a credential the vault records as held and served here is
        // rewritten from the entry, so the proxy serves and refreshes it.
        let mut account = account;
        let mut held_here = held_here;
        if device.custodian && account.holder.is_none() {
            if let Some(holder) =
                holder_record_to_restore(&snapshot, &account, &payload, &device.id)
            {
                registry.accounts[index].holder = Some(holder.clone());
                account.holder = Some(holder);
                held_here = true;
                changed_registry = true;
                report.warnings.push(format!(
                    "{}: the vault records this device as the holder of the login, but the \
                     registry had no holder record (a restored backup?); it is rewritten from \
                     the vault entry. The token's refresh history cannot be checked: a stale \
                     copy shows `needs_login` at its first refresh",
                    label_of(&account.name, account.agent)
                ));
            }
        }
        let single_holder = held_here
            || ah_credentials::held::is_single_holder_login(
                account.agent,
                account.credential_kind,
                &payload,
            );
        let outcome = if single_holder {
            publish_own_login(
                vault,
                config,
                &mut snapshot,
                &device,
                &account,
                &payload,
                held_here,
                options,
                &mut report.uploaded,
            )
            .await?
        } else {
            publish_reusable(vault, &mut snapshot, &device, &account, &payload)?
        };
        let label = label_of(&account.name, account.agent);
        let wrote = matches!(outcome, Published::Written(_));
        match outcome {
            Published::Written(id) | Published::Unchanged(id) => {
                if wrote {
                    report.published.push(format!("{label}/{id}"));
                }
                // Record the credential this device holds, with its secret's
                // path, so the view keeps it.
                let entry = &mut registry.accounts[index];
                let known = entry
                    .credentials
                    .iter()
                    .any(|credential| credential.id == id && credential.key_path.is_some());
                if !known {
                    entry.credentials.retain(|credential| credential.id != id);
                    entry.credentials.push(LocalCredential {
                        id,
                        key_path: Some(legacy_key_path(&account)),
                        in_vault: true,
                        ..LocalCredential::default()
                    });
                    changed_registry = true;
                }
            }
            Published::Withheld(reason) => {
                report.warnings.push(format!("{label}: not recorded in the vault: {reason}"));
            }
            Published::Copy { holder, reason } => copies.push((account, holder, reason)),
        }
    }
    let standings = seal_standings(vault, &mut snapshot, &device, &registry.accounts, select)?;
    report.sealed.extend(standings.sealed);
    if changed_registry {
        save_registry(config, &registry).await.context("save the credential registry")?;
    }
    // A copy is retired (renamed, never deleted) after the registry the loop
    // read is saved, so that the save cannot undo the retirement.
    for (account, holder, reason) in copies {
        let label = label_of(&account.name, account.agent);
        let renamed = custody::retire_account(config, &account, holder.custody_only())
            .await
            .with_context(|| format!("retire this device's copy of {label}"))?;
        report.skipped.push(format!(
            "{label}: {reason}; this device's copy is retired ({} file(s) renamed, never \
             deleted; `ah credentials remove` deletes it)",
            renamed.len()
        ));
    }
    Ok(report)
}

/// What [`seal_standings`] did, by account label (`<agent>:<name>`).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct StandingSeal {
    /// Accounts whose vault entry was sealed again with the registry's
    /// record.
    pub sealed: Vec<String>,
    /// Accounts whose entry already carried it.
    pub unchanged: Vec<String>,
    /// Accounts with a record that have no entry in the vault yet: the
    /// publish that records the account derives its entry with the record.
    pub not_in_vault: Vec<String>,
}

/// Seal the standing record of every account of `accounts` that `select`
/// accepts into its vault entry (`specs/Account-Onboarding.md` § Where the
/// record lives): the account's own state, written by any device as a
/// retire is, so a record set here reaches the account entry whether or not
/// this device holds a secret of the account (a metadata entry included).
/// The entry takes the merge of its record and the registry's
/// (`model::account_with_standing`); an entry already carrying it is not
/// written again. Only the account entry (`acct_<name>_<agent>`) is
/// written, never a credential object; an entry that carries a reusable
/// secret is resealed with that secret unchanged.
///
/// The one write path of the record into the vault, shared by every publish
/// ([`publish`]) and by `ah accounts disable|enable` ([`publish_standing`]).
fn seal_standings(
    vault: &mut Vault,
    snapshot: &mut VaultSnapshot,
    device: &ThisDevice,
    accounts: &[Account],
    select: &(dyn Fn(&Account) -> bool + Sync),
) -> Result<StandingSeal> {
    let mut outcome = StandingSeal::default();
    for account in accounts.iter().filter(|account| select(account)) {
        let Some(standing) = account.standing.as_ref() else {
            continue;
        };
        let label = label_of(&account.name, account.agent);
        let Some(entry) = snapshot.accounts.iter().find(|entry| {
            entry.account.name == account.name && entry.account.agent == account.agent
        }) else {
            outcome.not_in_vault.push(label);
            continue;
        };
        match model::account_with_standing(entry, Some(standing), &device.stamp()) {
            Some(next) => {
                seal_account_entry(vault, snapshot, &next)?;
                outcome.sealed.push(label);
            }
            None => outcome.unchanged.push(label),
        }
    }
    Ok(outcome)
}

/// Seal the registry's standing record of the accounts `select` accepts
/// into this device's vault ([`seal_standings`]), for `ah accounts
/// disable|enable`. `vault` must be unlocked. The sealed entries are
/// uploaded by the next push or sync, as a retire's are; `Ok(None)` when
/// this store is not a device of the vault.
pub async fn publish_standing(
    vault: &mut Vault,
    config: &CredentialsConfig,
    select: &(dyn Fn(&Account) -> bool + Sync),
) -> Result<Option<StandingSeal>> {
    let Some(device) = ThisDevice::read(vault, config) else {
        return Ok(None);
    };
    let mut snapshot = read_snapshot(vault)?;
    let registry = load_registry(config).await.context("load the credential registry")?;
    seal_standings(vault, &mut snapshot, &device, &registry.accounts, select).map(Some)
}

/// What publishing one account did.
enum Published {
    /// Entries were sealed; the credential id.
    Written(String),
    /// Everything was already in the vault; the credential id.
    Unchanged(String),
    /// Not recorded, and why (`account_name_taken`, `refresh_token_shared`,
    /// an older release's entry, ...).
    Withheld(String),
    /// This device's login is a copy of a credential another device holds
    /// (its refresh token is one the account records, Q76), or this
    /// device's claim lost to that device's earlier one (Q69, Q71): the
    /// local copy is retired, renamed and never deleted.
    Copy {
        /// The holder of the credential this login is a copy of.
        holder: HolderRecord,
        /// Why, for the report.
        reason: String,
    },
}

/// The other device that serves logins as the custodian, as this device's
/// view of the vault knows it: the holder of an active credential the proxy
/// serves, or of an older release's holder tombstone (which reads as
/// `llm-proxy`).
fn custodian_in(snapshot: &VaultSnapshot, this_device: &str) -> Option<HolderRecord> {
    let from_credentials = snapshot
        .credentials
        .iter()
        .filter(|credential| snapshot.effective_state_of(credential) == EntryState::Active)
        .filter_map(|credential| credential.holder.as_ref());
    let from_tombstones = snapshot
        .accounts
        .iter()
        .filter(|entry| entry.entry.is_none() && entry.is_holder_tombstone())
        .filter_map(|entry| entry.holder.as_ref());
    from_credentials
        .chain(from_tombstones)
        .find(|holder| {
            holder.serves_or_default() == HolderServes::LlmProxy && holder.device != this_device
        })
        .map(HolderRecord::custody_only)
}

/// Whether `credential` records the refresh-token hash `sha`: its family,
/// its handed-over hash, or one of its holder's recent hashes (Q84). An
/// empty `sha` (a login whose refresh token is not read) records nothing.
fn records_hash(snapshot: &VaultSnapshot, credential: &CredentialEntry, sha: &str) -> bool {
    !sha.is_empty()
        && (credential.credential.family_sha256 == sha
            || credential
                .holder
                .as_ref()
                .is_some_and(|holder| holder.handed_over_refresh_token_sha256 == sha)
            || snapshot
                .status_of(credential)
                .is_some_and(|status| status.recent_refresh_token_sha256.iter().any(|h| h == sha)))
}

/// The credential of `credentials`, held by another device than `device`,
/// that records `sha` ([`records_hash`]): the login is a copy of it.
fn credential_recording<'a>(
    snapshot: &VaultSnapshot,
    credentials: &'a [CredentialEntry],
    sha: &str,
    device: &str,
) -> Option<&'a CredentialEntry> {
    credentials.iter().find(|credential| {
        !credential.is_held_by(device) && records_hash(snapshot, credential, sha)
    })
}

/// The holder record to restore for `account`'s login `payload` on the
/// custodian `device` whose registry lost it (Q76, "held by this device,
/// present, but no holder record"): the custody fields of the active
/// credential of the account the vault records as held here and served by
/// the proxy, when the login is that credential (its id is the one this
/// device records, or, with no record left, its refresh token is one the
/// credential records). `None` otherwise.
fn holder_record_to_restore(
    snapshot: &VaultSnapshot,
    account: &Account,
    payload: &serde_json::Value,
    device: &str,
) -> Option<HolderRecord> {
    let entry = snapshot
        .account(&account.name, account.agent)
        .filter(|entry| entry.entry.is_some())?;
    let sha = custody::refresh_token_sha256(account.agent, payload).unwrap_or_default();
    let local_ids: BTreeSet<&str> = account
        .credentials
        .iter()
        .filter(|credential| credential.key_path.is_some() && !credential.id.is_empty())
        .map(|credential| credential.id.as_str())
        .collect();
    snapshot
        .credentials_of(entry)
        .into_iter()
        .filter(|credential| {
            credential.is_non_reusable()
                && credential.is_held_by(device)
                && snapshot.effective_state_of(credential) == EntryState::Active
                && credential.holder.as_ref().is_some_and(|holder| {
                    holder.serves_or_default() == HolderServes::LlmProxy
                        && holder.custody.unwrap_or(HolderCustody::Held) == HolderCustody::Held
                })
        })
        .find(|credential| {
            local_ids.contains(credential.credential.id.as_str())
                || (local_ids.is_empty() && records_hash(snapshot, credential, &sha))
        })
        .and_then(|credential| credential.holder.as_ref().map(HolderRecord::custody_only))
}

/// Record that the credential `name` of `agent` keeps on this device (at its
/// key path) is now the new sign-in `payload` (`ah credentials reauth`, or a
/// `mint` of the credential held here): same id and label, a new
/// `family_sha256` and `minted_at`, and its identity as the new token's
/// claims give it (`specs/Vault-Account-Credentials-Operations.md` § Minting
/// a credential in an existing account, "Re-authentication"). The next
/// publish records it in the credential entry; an identity that differs from
/// the account's is then listed `account_identity_mismatch`, and the proxy
/// does not serve it. Nothing happens for a login the vault does not record
/// as a credential yet (its first publish records the new family).
pub async fn record_new_family_here(
    config: &CredentialsConfig,
    name: &str,
    agent: AgentSoftware,
    payload: &serde_json::Value,
) -> Result<()> {
    let Some(family) = custody::refresh_token_sha256(agent, payload).filter(|sha| !sha.is_empty())
    else {
        return Ok(());
    };
    let identity = model::identity_of(agent, payload);
    let mut registry = load_registry(config).await.context("load the credential registry")?;
    let this_device = this_host_device_id(config);
    let Some(account) = registry
        .accounts
        .iter_mut()
        .find(|account| account.name == name && account.agent == agent)
    else {
        return Ok(());
    };
    let key_path = legacy_key_path(account);
    let Some(credential) = account.credentials.iter_mut().find(|credential| {
        credential.key_path.as_deref() == Some(key_path.as_str())
            && !credential.id.is_empty()
            && (credential.holder.is_none() || credential.is_held_by(this_device.as_deref()))
    }) else {
        return Ok(());
    };
    if credential.family_sha256 == family {
        return Ok(());
    }
    credential.family_sha256 = family;
    credential.minted_at = Some(Utc::now());
    if identity.source == IdentitySource::Claims {
        credential.provider_account_sha256 = identity.provider_account_sha256;
    }
    save_registry(config, &registry).await.context("save the credential registry")
}

/// What the vault's account of a login's name says about the login this
/// device stores under that name, for the push side of custody
/// ([`login_verdict`]; Q76 per credential, Q84, VAR-AREQ2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoginVerdict {
    /// The vault has no account entry of the two-level model under the name
    /// (none, an older release's sealed copy or holder tombstone): the rules
    /// from before this model apply.
    NotRecorded,
    /// A copy of a credential another device holds: its refresh-token hash
    /// is one the account records. The publish retires it; it is never
    /// handed over.
    CopyOf {
        /// The holder of the credential it copies.
        holder: HolderRecord,
    },
    /// This device's own credential of the account: recorded as held here,
    /// or a sign-in of the account's claimed identity whose refresh token
    /// the account does not record (the publish records it as a further
    /// credential). It stays on this device.
    Own {
        /// Whether `target` (the custodian a handover would go to) holds an
        /// active credential of the account: the custodian then keeps its
        /// own and this one is not handed over.
        target_holds: bool,
    },
    /// Neither: the publish decides (`account_name_taken`,
    /// `identity_assertion_required`).
    Undecided,
}

/// What the vault (`snapshot`, this device's view) says about `payload`, the
/// login `account` stores here, when this device is `device` and a handover
/// would go to `target`.
pub fn login_verdict(
    snapshot: &VaultSnapshot,
    account: &Account,
    payload: &serde_json::Value,
    device: &str,
    target: Option<&str>,
) -> LoginVerdict {
    let Some(entry) = snapshot
        .account(&account.name, account.agent)
        .filter(|entry| entry.entry.is_some() && entry.lifecycle_state() == EntryState::Active)
    else {
        return LoginVerdict::NotRecorded;
    };
    let credentials: Vec<CredentialEntry> = snapshot
        .credentials_of(entry)
        .into_iter()
        .filter(|credential| snapshot.effective_state_of(credential) == EntryState::Active)
        .cloned()
        .collect();
    let target_holds = target
        .is_some_and(|target| credentials.iter().any(|credential| credential.is_held_by(target)));
    let local_ids: BTreeSet<&str> = account
        .credentials
        .iter()
        .filter(|credential| credential.key_path.is_some() && !credential.id.is_empty())
        .map(|credential| credential.id.as_str())
        .collect();
    if credentials.iter().any(|credential| {
        credential.is_held_by(device) && local_ids.contains(credential.credential.id.as_str())
    }) {
        return LoginVerdict::Own { target_holds };
    }
    let sha = custody::refresh_token_sha256(account.agent, payload).unwrap_or_default();
    if let Some(copied) = credential_recording(snapshot, &credentials, &sha, device) {
        if let Some(holder) = copied.holder.clone() {
            return LoginVerdict::CopyOf { holder };
        }
    }
    let identity = model::identity_of(account.agent, payload);
    let same = entry
        .entry
        .as_ref()
        .and_then(|meta| meta.identity.as_ref())
        .is_some_and(|recorded| identity.same_claimed_account(recorded));
    if same {
        LoginVerdict::Own { target_holds }
    } else {
        LoginVerdict::Undecided
    }
}

/// The answer to a terminal prompt.
pub(crate) enum Confirmation {
    Yes,
    Declined,
    NoTerminal,
}

/// Ask `question` on the terminal (`[y/N]`), after `explanation`. Without a
/// terminal nothing is asked.
pub(crate) fn confirm_on_terminal(explanation: &str, question: &str) -> Result<Confirmation> {
    use std::io::{BufRead as _, IsTerminal as _, Write as _};
    if !(std::io::stdin().is_terminal() && std::io::stderr().is_terminal()) {
        return Ok(Confirmation::NoTerminal);
    }
    let mut err = std::io::stderr().lock();
    if !explanation.is_empty() {
        writeln!(err, "{explanation}")?;
    }
    write!(err, "{question} [y/N] ")?;
    err.flush()?;
    drop(err);
    let mut answer = String::new();
    std::io::stdin()
        .lock()
        .read_line(&mut answer)
        .context("read the confirmation")?;
    Ok(
        if matches!(answer.trim(), "y" | "Y" | "yes" | "YES" | "Yes") {
            Confirmation::Yes
        } else {
            Confirmation::Declined
        },
    )
}

/// The code of a claim of a copy sealed before Q59 that was not confirmed on
/// a terminal (Q69).
pub const CLAIM_NOT_CONFIRMED: &str = "claim_not_confirmed";

/// Publish the single-holder login `account` stores here.
#[allow(clippy::too_many_arguments)]
async fn publish_own_login(
    vault: &mut Vault,
    config: &CredentialsConfig,
    snapshot: &mut VaultSnapshot,
    device: &ThisDevice,
    account: &Account,
    payload: &serde_json::Value,
    held_here: bool,
    options: PublishOptions<'_>,
    uploaded: &mut std::collections::BTreeMap<String, u64>,
) -> Result<Published> {
    if held_here {
        let problems = custody::held_record_problems(config, account).await;
        if !problems.is_empty() {
            return Ok(Published::Withheld(format!(
                "its holder record has problems ({})",
                problems
                    .iter()
                    .map(custody::HeldRecordProblem::code)
                    .collect::<Vec<_>>()
                    .join(", ")
            )));
        }
    }
    let identity = model::identity_of(account.agent, payload);
    let refresh_sha = custody::refresh_token_sha256(account.agent, payload).unwrap_or_default();

    // An account merged into another (Q82 rule 5): the merge re-recorded its
    // credentials under that account, and this device keeps its key file
    // where it is; it reports to the account it was merged into.
    let vault_name = snapshot
        .account(&account.name, account.agent)
        .and_then(|entry| entry.entry.as_ref())
        .and_then(|meta| meta.merged_into.clone())
        .filter(|target| *target != account.name)
        .unwrap_or_else(|| account.name.clone());
    let mut vault_account = account.clone();
    vault_account.name = vault_name.clone();
    let existing = snapshot.account(&vault_name, account.agent).cloned();

    // A credential this device attached to the account (`add`, `mint`,
    // `import` into an existing account, Q85) that the vault does not have
    // yet: recorded as attached, with the checks it passed then.
    let pending = account
        .credentials
        .iter()
        .find(|credential| {
            credential.key_path.is_some()
                && credential.minted_by.is_some()
                && !credential.id.is_empty()
                && !snapshot
                    .credentials
                    .iter()
                    .any(|recorded| recorded.credential.id == credential.id)
        })
        .cloned();

    // Which account entry this login is recorded under.
    let base: Option<RegistryVaultPayload> = match &existing {
        None => None,
        Some(entry) if entry.lifecycle_state() >= EntryState::Retired => {
            let ended_at = entry
                .deleted_at
                .or(entry.entry.as_ref().and_then(|meta| meta.retired_at))
                .unwrap_or(entry.account.created);
            if account.created <= ended_at {
                return Ok(Published::Withheld(
                    if entry.lifecycle_state() == EntryState::Retired {
                        "the account is retired in the vault; a new login under its name (`ah \
                         credentials add`) starts a new generation"
                    } else {
                        "removed on another device (`ah credentials pull` retires this copy)"
                    }
                    .into(),
                ));
            }
            // The name was added again here after it was retired or removed: a
            // new generation, continuing the entry's revision (Q73).
            Some(entry.clone())
        }
        Some(entry) if !entry.tombstone => {
            if !entry.is_rotating() {
                return Ok(Published::Withheld(format!(
                    "{}: the vault's account of this name is a shareable credential",
                    model::ACCOUNT_NAME_TAKEN
                )));
            }
            // A copy sealed for every device by an older release (Q60). A
            // login this device holds through a holder record replaces it
            // (Q76); any other is claimed only explicitly, on the operator's
            // confirmation, and never by a workstation while a custodian
            // exists (Q69; Open Question 6, Option A).
            if !held_here {
                if !options.explicit_claims {
                    return Ok(Published::Withheld(
                        "unclaimed: the vault holds a copy sealed by an older release and no \
                         holder is recorded (`ah credentials push --account <ACCOUNT>` on the \
                         device that should hold it claims it)"
                            .into(),
                    ));
                }
                if let Some(custodian) = custodian_in(snapshot, &device.id) {
                    return Ok(Published::Withheld(format!(
                        "unclaimed: the vault holds a copy sealed by an older release, and while \
                         a custodian exists (device {}) a workstation does not claim it; `ah \
                         credentials push` hands it over to the LLM proxy host when the server \
                         names it, or adopt it there (`ah credentials push --include-rotating \
                         --account <ACCOUNT>` on the custodian)",
                        custodian.device_name.as_deref().unwrap_or(&custodian.device)
                    )));
                }
                let label = label_of(&account.name, account.agent);
                match confirm_on_terminal(
                    &format!(
                        "{label}: the vault holds a copy of this login sealed for every device by \
                         an older release, and no device is recorded as its holder. Claiming it \
                         makes this device its one holder; another device that pulled the copy \
                         may still use it, and whichever of the two refreshes second presents a \
                         spent token, which the provider answers by revoking the login. Run `ah \
                         credentials pull` on every other device afterwards (it retires a copy \
                         it has)."
                    ),
                    &format!("Claim {label} on this device?"),
                )? {
                    Confirmation::Yes => {}
                    Confirmation::Declined => {
                        return Ok(Published::Withheld(format!(
                            "{CLAIM_NOT_CONFIRMED}: the claim was declined"
                        )));
                    }
                    Confirmation::NoTerminal => {
                        return Ok(Published::Withheld(format!(
                            "{CLAIM_NOT_CONFIRMED}: claiming a copy sealed for every device needs \
                             the operator's confirmation on a terminal"
                        )));
                    }
                }
            }
            Some(entry.clone())
        }
        Some(entry) if entry.entry.is_none() => {
            // An older release's holder tombstone: the holder upgrades its
            // own (Q78); another device's waits for that holder.
            let holder = entry.holder.as_ref().map(|holder| holder.device.as_str());
            if holder != Some(device.id.as_str()) {
                return Ok(Published::Withheld(format!(
                    "held by device {} (an older release's entry); recorded when that holder \
                     syncs",
                    holder.unwrap_or("?")
                )));
            }
            Some(entry.clone())
        }
        Some(entry) => Some(entry.clone()),
    };
    // A removal or an older release's sealed copy is replaced by a new
    // record: none of its credentials carries over.
    let fresh = base
        .as_ref()
        .is_some_and(|entry| entry.lifecycle_state() >= EntryState::Retired || !entry.tombstone);
    let generation = match &base {
        Some(entry) if !fresh => entry.account.created,
        _ => account.created,
    };
    let credentials: Vec<CredentialEntry> = match &base {
        Some(entry) if entry.entry.is_some() && !fresh => {
            snapshot.credentials_of(entry).into_iter().cloned().collect()
        }
        _ => Vec::new(),
    };

    // This device's credential of the account, if the vault has it.
    let local_ids: BTreeSet<&str> = account
        .credentials
        .iter()
        .filter(|credential| credential.key_path.is_some())
        .map(|credential| credential.id.as_str())
        .collect();
    let mine = credentials
        .iter()
        .find(|credential| {
            credential.is_held_by(&device.id)
                && (local_ids.contains(credential.credential.id.as_str())
                    || records_hash(snapshot, credential, &refresh_sha)
                    || local_ids.is_empty())
        })
        .or_else(|| {
            // This device's own credential recorded under another creation of
            // the name (two devices created it before either saw the other's
            // entry; the merge keeps the earlier creation): it is still this
            // login's credential, never a reason to record a second one.
            snapshot.credentials.iter().find(|credential| {
                !fresh
                    && credential.account.name == vault_name
                    && credential.account.agent == account.agent
                    && credential.entry.state == EntryState::Active
                    && credential.is_held_by(&device.id)
                    && local_ids.contains(credential.credential.id.as_str())
            })
        })
        .cloned();
    // A credential of another creation of the name joins the account's list,
    // so the derived entry counts it.
    let mut credentials = credentials;
    if let Some(own) = mine.as_ref() {
        if !credentials.iter().any(|known| known.credential.id == own.credential.id) {
            credentials.push(own.clone());
        }
    }

    // Two credential entries of one token family held by two devices (two
    // independent creations of the account name from one login, each before
    // it saw the other's, which a claim's compare-and-set cannot order:
    // their ids differ): the earlier claim keeps it, then the lower device
    // id (Q71). The later claimer retires its copy and its credential entry
    // is removed, so the family has one holder.
    if let Some(own) = mine.as_ref().filter(|_| !held_here) {
        let own_holder = own.holder.clone().expect("a credential held here has a holder");
        let rival = credentials.iter().find(|credential| {
            credential.credential.id != own.credential.id
                && credential.is_non_reusable()
                && credential.entry.state == EntryState::Active
                && !credential.is_held_by(&device.id)
                && records_hash(snapshot, credential, &refresh_sha)
        });
        if let Some(rival) = rival {
            let rival_holder = rival.holder.clone().expect("filtered on a holder");
            if (rival_holder.since, rival_holder.device.as_str())
                < (own_holder.since, own_holder.device.as_str())
            {
                let removed =
                    model::credential_with_state(own, EntryState::Removed, &device.stamp());
                seal_credential(vault, snapshot, &removed)?;
                return Ok(Published::Copy {
                    reason: format!(
                        "{}: credential {} held by {} records the same login and was claimed \
                         first (the earlier claim keeps it, Q71); this device's credential {} is \
                         removed",
                        model::REFRESH_TOKEN_SHARED,
                        rival.credential.label,
                        holder_name(&rival_holder),
                        own.credential.label
                    ),
                    holder: rival_holder,
                });
            }
        }
    }

    // Custody held through a holder record (written by hand, by an older
    // release, or by an adoption) of a login another device recorded as a
    // credential: this device publishes its own claim with its recorded
    // `since`, and the merge keeps the earlier claim (Q71); the later
    // claimer retires its copy.
    let contested = if mine.is_none() && held_here {
        credential_recording(snapshot, &credentials, &refresh_sha, &device.id)
            .filter(|credential| {
                credential.is_non_reusable()
                    && credential.entry.state == EntryState::Active
                    && !credential.is_held_by(&device.id)
            })
            .cloned()
    } else {
        None
    };

    if mine.is_none() && contested.is_none() {
        if let Some(entry) = base.as_ref().filter(|entry| entry.entry.is_some() && !fresh) {
            let recorded = entry.entry.as_ref().and_then(|meta| meta.identity.clone());
            if let Some(recorded) = &recorded {
                if identity.conflicts_with(recorded) {
                    return Ok(Published::Withheld(format!(
                        "{}: the vault's account of this name belongs to another provider \
                         account; add this login under another name",
                        model::ACCOUNT_NAME_TAKEN
                    )));
                }
            }
            if let Some(copied) =
                credential_recording(snapshot, &credentials, &refresh_sha, &device.id)
            {
                // Q76: a login whose refresh token another credential of the
                // account records is a copy of it.
                let Some(holder) = copied.holder.clone() else {
                    return Ok(Published::Withheld(format!(
                        "{}: its refresh token is one the account records",
                        model::REFRESH_TOKEN_SHARED
                    )));
                };
                return Ok(Published::Copy {
                    reason: format!(
                        "{}: its refresh token is one the account records for credential {} \
                         held by {} (a copy, never a credential of its own)",
                        model::REFRESH_TOKEN_SHARED,
                        copied.credential.label,
                        holder.device_name.as_deref().unwrap_or(&holder.device)
                    ),
                    holder,
                });
            }
            let same = recorded
                .as_ref()
                .is_some_and(|recorded| identity.same_claimed_account(recorded));
            let others_hold = credentials.iter().any(|credential| {
                credential.entry.state == EntryState::Active && !credential.is_held_by(&device.id)
            });
            let asserted = pending.as_ref().is_some_and(|pending| pending.identity_asserted);
            if !asserted && others_hold && !same {
                return Ok(Published::Withheld(format!(
                    "{}: the account's identity, or this login's, is not known, so attaching \
                     it to the account needs the operator's assertion",
                    model::IDENTITY_ASSERTION_REQUIRED
                )));
            }
        }
    }

    let now = Utc::now();
    let serves = match (held_here, &pending) {
        (true, _) => account.holder.as_ref().and_then(|holder| holder.serves).unwrap_or(
            if device.custodian {
                HolderServes::LlmProxy
            } else {
                HolderServes::Device
            },
        ),
        (false, Some(pending)) => pending
            .holder
            .as_ref()
            .and_then(|holder| holder.serves)
            .unwrap_or(HolderServes::Device),
        // What the vault records for this device's credential stands: a
        // re-publish never turns a credential the proxy serves into one it
        // does not.
        (false, None) => mine
            .as_ref()
            .and_then(|credential| credential.holder.as_ref())
            .and_then(|holder| holder.serves)
            .unwrap_or(HolderServes::Device),
    };
    // The custody the vault records for this device's credential stands (its
    // `since`, a successor's `handover_from`); a first record takes the
    // holder record this device keeps (written by hand, by an older release
    // or by an adoption), else the attachment's, else a claim starting now.
    let mut holder = match (
        mine.as_ref().and_then(|credential| credential.holder.clone()),
        held_here,
    ) {
        (Some(recorded), _) => recorded.custody_only(),
        (None, true) => account.holder.clone().expect("held here").custody_only(),
        (None, false) => match pending.as_ref().and_then(|pending| pending.holder.clone()) {
            Some(attached) => attached.custody_only(),
            None => {
                // A claim starts custody now (Q71 orders two claims by it).
                let mut holder = HolderRecord::new(device.id.clone(), String::new());
                holder.since = now;
                holder
            }
        },
    };
    // T2 of a handover (Q72, Q76): this device stored the credential and the
    // vault still says it is pending to it; it now holds it, from now, with
    // `handover_from` kept so the merge recognizes it as the successor.
    if let Some(recorded) = mine
        .as_ref()
        .and_then(|credential| credential.holder.as_ref())
        .filter(|recorded| recorded.custody == Some(HolderCustody::HandoverPending))
    {
        holder.since = now;
        if holder.handover_from.is_none() {
            holder.handover_from = recorded.handover_from.clone();
        }
        if holder.handed_over_refresh_token_sha256.is_empty() {
            holder.handed_over_refresh_token_sha256 =
                recorded.handed_over_refresh_token_sha256.clone();
        }
    }
    holder.device_name = device.name.clone();
    holder.serves = Some(serves);
    holder.custody = Some(HolderCustody::Held);

    let taken: Vec<&str> = credentials.iter().map(|c| c.credential.label.as_str()).collect();
    let mut fresh_claim = false;
    let credential = match (mine, contested, &pending) {
        (Some(recorded), _, _) => {
            let mut updated = recorded;
            updated.holder = Some(holder.clone());
            // A re-authentication of this credential on its holder (`reauth`,
            // or a `mint` of the credential held here) started a new token
            // family: same id and label, the new `family_sha256`, `minted_at`
            // and identity (Q85, "Re-authentication").
            if let Some(local) = account.credentials.iter().find(|local| {
                local.id == updated.credential.id
                    && !local.family_sha256.is_empty()
                    && local.family_sha256 != updated.credential.family_sha256
                    && local.minted_at.is_some_and(|at| at > updated.credential.minted_at)
            }) {
                updated.credential.family_sha256 = local.family_sha256.clone();
                updated.credential.minted_at = local.minted_at.unwrap_or(now);
                if !local.provider_account_sha256.is_empty() {
                    updated.credential.provider_account_sha256 =
                        local.provider_account_sha256.clone();
                }
            }
            updated
        }
        (None, Some(contested), _) => {
            let mut claim = contested;
            claim.holder = Some(holder.clone());
            claim
        }
        (None, None, Some(pending)) => {
            let minted_by = pending.minted_by.unwrap_or(MintedBy::SignIn);
            if minted_by == MintedBy::Import && !refresh_sha.is_empty() {
                if let Some(copied) =
                    credential_recording(snapshot, &credentials, &refresh_sha, &device.id)
                {
                    return Ok(Published::Withheld(format!(
                        "{}: its refresh token is one the account records for credential {} (a \
                         copy, never a credential of its own)",
                        model::REFRESH_TOKEN_SHARED,
                        copied.credential.label
                    )));
                }
            }
            CredentialEntry {
                format: ACCOUNT_CREDENTIAL_FORMAT.to_string(),
                account: CredentialAccountRef {
                    name: vault_name.clone(),
                    agent: account.agent,
                    created: generation,
                },
                credential: CredentialInfo {
                    id: pending.id.clone(),
                    label: unique_label(
                        &Some(pending.label.clone())
                            .filter(|label| !label.is_empty())
                            .unwrap_or_else(|| device.label()),
                        &taken,
                    ),
                    kind: CredentialReuse::NonReusable,
                    credential_kind: pending
                        .credential_kind
                        .or(account.credential_kind)
                        .or(Some(CredentialKind::RotatingToken)),
                    minted_at: pending.minted_at.unwrap_or(now),
                    minted_on: if pending.minted_on.is_empty() {
                        device.id.clone()
                    } else {
                        pending.minted_on.clone()
                    },
                    minted_by,
                    family_sha256: if pending.family_sha256.is_empty() {
                        refresh_sha.clone()
                    } else {
                        pending.family_sha256.clone()
                    },
                    provider_account_sha256: identity.provider_account_sha256.clone(),
                },
                holder: Some(holder.clone()),
                secret: None,
                secret_in: None,
                entry: CredentialEntryMeta {
                    revision: 0,
                    state: EntryState::Active,
                    retired_at: None,
                    updated_at: now,
                    updated_by: device.id.clone(),
                },
            }
        }
        (None, None, None) => {
            // A claim of a login that exists before this design (the
            // automatic claim of migration, an adoption, a custody taken by
            // `add` or `import`, or the explicit claim of a sealed copy):
            // its id is derived from its token family, so two claims of one
            // family are one object and the relay orders them (Q69).
            let minted_by = options.minted_by.unwrap_or(MintedBy::Migration);
            fresh_claim = true;
            CredentialEntry {
                format: ACCOUNT_CREDENTIAL_FORMAT.to_string(),
                account: CredentialAccountRef {
                    name: vault_name.clone(),
                    agent: account.agent,
                    created: generation,
                },
                credential: CredentialInfo {
                    id: match minted_by {
                        MintedBy::Migration | MintedBy::Adoption => model::claim_credential_id(
                            &vault_name,
                            account.agent,
                            generation,
                            &refresh_sha,
                        ),
                        _ => model::new_credential_id(),
                    },
                    label: unique_label(&device.label(), &taken),
                    kind: CredentialReuse::NonReusable,
                    credential_kind: account
                        .credential_kind
                        .or(Some(CredentialKind::RotatingToken)),
                    minted_at: holder.since,
                    minted_on: device.id.clone(),
                    minted_by,
                    family_sha256: refresh_sha.clone(),
                    provider_account_sha256: identity.provider_account_sha256.clone(),
                },
                holder: Some(holder.clone()),
                secret: None,
                secret_in: None,
                entry: CredentialEntryMeta {
                    revision: 0,
                    state: EntryState::Active,
                    retired_at: None,
                    updated_at: now,
                    updated_by: device.id.clone(),
                },
            }
        }
    };
    let id = credential.credential.id.clone();
    let mut wrote = write_credential(vault, snapshot, device, credential.clone())?;

    // Q69: a claim is uploaded at once, against the version it read. When
    // the relay refuses it (`409`), the sync client fetches the other
    // version and the merge decides (the earlier claim keeps the credential,
    // Q71); a claim that lost leaves this device's login a copy, retired.
    let mut credential = credential;
    if fresh_claim && wrote {
        if let Some(client) = options.relay {
            let object_id = credential.object_id();
            let mut pushed = ah_vault_sync_client::SyncReport::default();
            match client.push_objects(vault, std::slice::from_ref(&object_id), &mut pushed).await {
                Ok(()) => {
                    if let Some(state) = vault.read_sync_state()?.objects.get(&object_id) {
                        uploaded.insert(object_id.clone(), state.version);
                    }
                    if let Some(now_recorded) =
                        open_plaintext(vault, &object_id).and_then(|p| CredentialEntry::parse(&p))
                    {
                        snapshot.credentials.retain(|known| known.object_id() != object_id);
                        snapshot.credentials.push(now_recorded.clone());
                        if !now_recorded.is_held_by(&device.id) {
                            let winner = now_recorded
                                .holder
                                .clone()
                                .expect("a credential held by another device has a holder");
                            return Ok(Published::Copy {
                                reason: format!(
                                    "another device claimed this login first (device {}); the \
                                     earlier claim keeps it (Q69)",
                                    winner.device_name.as_deref().unwrap_or(&winner.device)
                                ),
                                holder: winner,
                            });
                        }
                        credential = now_recorded;
                    }
                }
                Err(error) => {
                    // Sealed locally: the next push uploads it, and the merge
                    // decides then.
                    tracing::warn!(%error, "the claim of {object_id} was not uploaded yet");
                }
            }
        }
    }

    if snapshot.effective_state_of(&credential) == EntryState::Active {
        wrote |= write_status(
            vault,
            snapshot,
            device,
            &vault_account,
            account,
            Some(payload),
            &credential,
            &refresh_sha,
        )?;
    }

    // The account entry, with its derived fields recomputed.
    let mut all: Vec<CredentialEntry> =
        credentials.into_iter().filter(|entry| entry.credential.id != id).collect();
    all.push(credential);
    let recorded_identity = base
        .as_ref()
        .filter(|entry| entry.lifecycle_state() == EntryState::Active)
        .and_then(|entry| entry.entry.as_ref())
        .and_then(|meta| meta.identity.clone());
    let account_identity = match &pending {
        Some(pending) if pending.identity_asserted => Some(model::identity_after_attach(
            recorded_identity.as_ref(),
            &identity,
            true,
        )),
        _ if identity.source == IdentitySource::Claims => {
            model::merge_identity(recorded_identity.as_ref(), Some(&identity))
        }
        _ => recorded_identity.or_else(|| Some(identity.clone())),
    };
    // Two creations of the name (a credential of this device recorded under
    // an earlier one than the entry read): the account keeps the earlier
    // creation, as the merge of Q88 does, never the later one.
    let earliest = all
        .iter()
        .filter(|credential| credential.entry.state == EntryState::Active)
        .map(|credential| credential.account.created)
        .min();
    let base = base.map(|mut entry| {
        if let Some(earliest) = earliest.filter(|earliest| {
            !fresh
                && entry.lifecycle_state() == EntryState::Active
                && *earliest < entry.account.created
        }) {
            entry.account.created = earliest;
        }
        entry
    });
    wrote |= write_account_entry(
        vault,
        snapshot,
        device,
        &vault_account,
        base.as_ref(),
        &all,
        account_identity.as_ref(),
    )?;
    Ok(if wrote {
        Published::Written(id)
    } else {
        Published::Unchanged(id)
    })
}

/// Publish a shareable (reusable) account this device stores: the sealed
/// envelope the reconcile already wrote gains its `entry`, and the
/// credential gets an entry of its own whose secret is the account entry's
/// (`secret_in = "account-entry"`).
fn publish_reusable(
    vault: &mut Vault,
    snapshot: &mut VaultSnapshot,
    device: &ThisDevice,
    account: &Account,
    payload: &serde_json::Value,
) -> Result<Published> {
    let Some(entry) = snapshot.account(&account.name, account.agent).cloned() else {
        return Ok(Published::Withheld("not sealed into the vault yet".into()));
    };
    if entry.tombstone || entry.is_rotating() {
        return Ok(Published::Withheld(
            "the vault's entry of this name is not this credential".into(),
        ));
    }
    let credentials: Vec<CredentialEntry> =
        snapshot.credentials_of(&entry).into_iter().cloned().collect();
    let primary_id = entry.entry.as_ref().and_then(|meta| meta.primary_credential.clone());
    let recorded = credentials
        .iter()
        .find(|credential| Some(&credential.credential.id) == primary_id.as_ref())
        .or_else(|| {
            credentials
                .iter()
                .find(|credential| credential.secret_in.as_deref() == Some(SECRET_IN_ACCOUNT_ENTRY))
        })
        .cloned();
    let now = Utc::now();
    let identity = model::identity_of(account.agent, payload);
    let credential = match recorded {
        Some(recorded) => recorded,
        None => {
            let taken: Vec<&str> =
                credentials.iter().map(|c| c.credential.label.as_str()).collect();
            CredentialEntry {
                format: ACCOUNT_CREDENTIAL_FORMAT.to_string(),
                account: CredentialAccountRef {
                    name: account.name.clone(),
                    agent: account.agent,
                    created: entry.account.created,
                },
                credential: CredentialInfo {
                    id: primary_id
                        .clone()
                        .filter(|id| model::is_credential_id(id))
                        .unwrap_or_else(model::new_credential_id),
                    label: unique_label(reusable_label(account.agent, payload), &taken),
                    kind: CredentialReuse::Reusable,
                    credential_kind: account.credential_kind,
                    minted_at: account.created.min(now),
                    minted_on: device.id.clone(),
                    minted_by: MintedBy::Migration,
                    family_sha256: String::new(),
                    provider_account_sha256: identity.provider_account_sha256.clone(),
                },
                holder: None,
                secret: None,
                secret_in: Some(SECRET_IN_ACCOUNT_ENTRY.to_string()),
                entry: CredentialEntryMeta {
                    revision: 0,
                    state: EntryState::Active,
                    retired_at: None,
                    updated_at: now,
                    updated_by: device.id.clone(),
                },
            }
        }
    };
    let id = credential.credential.id.clone();
    let mut wrote = write_credential(vault, snapshot, device, credential.clone())?;
    let mut all: Vec<CredentialEntry> =
        credentials.into_iter().filter(|entry| entry.credential.id != id).collect();
    all.push(credential);
    let recorded_identity = entry.entry.as_ref().and_then(|meta| meta.identity.clone());
    let identity = if identity.source == IdentitySource::Claims {
        model::merge_identity(recorded_identity.as_ref(), Some(&identity))
    } else {
        recorded_identity.or_else(|| Some(identity.clone()))
    };
    wrote |= write_account_entry(
        vault,
        snapshot,
        device,
        account,
        Some(&entry),
        &all,
        identity.as_ref(),
    )?;
    Ok(if wrote {
        Published::Written(id)
    } else {
        Published::Unchanged(id)
    })
}

/// Seal `credential` unless the vault already has the same content; the
/// revision continues from the recorded one. Updates `snapshot`.
fn write_credential(
    vault: &mut Vault,
    snapshot: &mut VaultSnapshot,
    device: &ThisDevice,
    mut credential: CredentialEntry,
) -> Result<bool> {
    let id = credential.object_id();
    let recorded = snapshot.credentials.iter().position(|entry| entry.object_id() == id);
    if let Some(index) = recorded {
        let recorded = &snapshot.credentials[index];
        let mut merged = model::merge_credential_entries(recorded, &credential, &device.stamp());
        // The holder's own write of its custody fields (its name, what it
        // serves) stands when the merge keeps it the holder.
        let ours = |entry: &CredentialEntry| entry.is_held_by(&device.id);
        if ours(&merged) && ours(&credential) {
            merged.holder = credential.holder.as_ref().map(HolderRecord::custody_only);
        }
        if model::same_credential_entry(recorded, &merged) {
            return Ok(false);
        }
        credential = merged;
        snapshot.credentials.remove(index);
    } else {
        credential.entry.revision += 1;
        credential.entry.updated_at = Utc::now();
        credential.entry.updated_by = device.id.clone();
    }
    seal(vault, &id, &credential.to_bytes()?)?;
    snapshot.credentials.push(credential);
    Ok(true)
}

/// Seal `credential` as it is (a lifecycle or merge write computed by the
/// model), unless the vault already has the same content. Updates
/// `snapshot`.
fn seal_credential(
    vault: &mut Vault,
    snapshot: &mut VaultSnapshot,
    credential: &CredentialEntry,
) -> Result<bool> {
    let id = credential.object_id();
    if snapshot.credentials.iter().any(|recorded| {
        recorded.object_id() == id && model::same_credential_entry(recorded, credential)
    }) {
        return Ok(false);
    }
    seal(vault, &id, &credential.to_bytes()?)?;
    snapshot.credentials.retain(|recorded| recorded.object_id() != id);
    snapshot.credentials.push(credential.clone());
    Ok(true)
}

/// Seal the account entry `payload` as it is. Updates `snapshot`.
fn seal_account_entry(
    vault: &mut Vault,
    snapshot: &mut VaultSnapshot,
    payload: &RegistryVaultPayload,
) -> Result<()> {
    let id = vault_bridge::registry_object_id(&payload.account.name, &payload.account.agent);
    seal(vault, &id, &payload.to_bytes()?)?;
    snapshot.accounts.retain(|entry| {
        !(entry.account.name == payload.account.name
            && entry.account.agent == payload.account.agent)
    });
    snapshot.accounts.push(payload.clone());
    Ok(())
}

/// The state a holder reports for a credential the vault records as held by
/// it whose secret is not on it (Q76): not served, listed `secret missing`
/// on every device, never reassigned automatically.
pub const SECRET_MISSING: &str = "secret_missing";

/// Seal `secret_missing` in the status object of each active non-reusable
/// credential of `account`'s vault account that this device holds (`account`
/// has no key file here). Returns the label of the first one reported, or
/// `None` when the vault records no such credential.
fn report_missing_secret(
    vault: &mut Vault,
    snapshot: &mut VaultSnapshot,
    device: &ThisDevice,
    account: &Account,
) -> Result<Option<String>> {
    let vault_name = snapshot
        .account(&account.name, account.agent)
        .and_then(|entry| entry.entry.as_ref())
        .and_then(|meta| meta.merged_into.clone())
        .unwrap_or_else(|| account.name.clone());
    let Some(entry) = snapshot.account(&vault_name, account.agent).cloned() else {
        return Ok(None);
    };
    let held: Vec<CredentialEntry> = snapshot
        .credentials_of(&entry)
        .into_iter()
        .filter(|credential| {
            credential.is_non_reusable()
                && credential.is_held_by(&device.id)
                && credential
                    .holder
                    .as_ref()
                    .is_none_or(|holder| holder.custody != Some(HolderCustody::HandoverPending))
                && snapshot.effective_state_of(credential) == EntryState::Active
        })
        .cloned()
        .collect();
    let mut vault_account = account.clone();
    vault_account.name = vault_name;
    let mut first = None;
    for credential in &held {
        write_status(
            vault,
            snapshot,
            device,
            &vault_account,
            account,
            None,
            credential,
            "",
        )?;
        first.get_or_insert_with(|| credential.credential.label.clone());
    }
    Ok(first)
}

/// The refresh state a holder reports for `account` (Q70's states).
fn holder_state_of(account: &Account, held_here: bool) -> (String, String) {
    if held_here {
        let holder = account.holder.as_ref().expect("held here");
        let state = match holder.last_refresh_error.as_str() {
            "" => "ok",
            held::REUSE_DETECTED => "reuse_detected",
            held::NEEDS_LOGIN => "needs_login",
            held::REFRESH_UNAVAILABLE => "refresh_unavailable",
            _ => "needs_login",
        };
        return (state.to_string(), holder.last_refresh_error_reason.clone());
    }
    let state = match account.status {
        AccountStatus::Expired => "expired",
        AccountStatus::Error => "error",
        _ => "active",
    };
    (state.to_string(), String::new())
}

/// Seal the status object of the non-reusable `credential` when it changed
/// enough or the last one is an hour old (Q70, Q87). Only its holder (this
/// device) writes it. `vault_account` names the account the credential is
/// recorded under (the account an absorbed one was merged into), `account`
/// the registry entry this device stores the login under.
#[allow(clippy::too_many_arguments)]
fn write_status(
    vault: &mut Vault,
    snapshot: &mut VaultSnapshot,
    device: &ThisDevice,
    vault_account: &Account,
    account: &Account,
    payload: Option<&serde_json::Value>,
    credential: &CredentialEntry,
    refresh_sha: &str,
) -> Result<bool> {
    let Some(holder) = credential.holder.as_ref() else {
        return Ok(false);
    };
    let held_here = held::is_held_by(account, Some(&device.id));
    let (state, reason) = match payload {
        Some(_) => holder_state_of(account, held_here),
        None => (SECRET_MISSING.to_string(), String::new()),
    };
    let id = model::credential_status_id(
        &vault_account.name,
        vault_account.agent,
        &credential.credential.id,
    );
    let previous = snapshot
        .statuses
        .iter()
        .filter(|status| status.object_id() == id)
        .max_by_key(|status| status.sequence)
        .cloned();
    let now = Utc::now();
    let same_custody = previous.as_ref().is_some_and(|previous| previous.matches_holder(holder));
    let since = match &previous {
        Some(previous) if same_custody && previous.holder_state.state == state => {
            previous.holder_state.since
        }
        _ => now,
    };
    let status = CredentialStatus {
        format: CREDENTIAL_STATUS_FORMAT.to_string(),
        account: StatusAccountRef {
            name: vault_account.name.clone(),
            agent: vault_account.agent,
        },
        credential_id: credential.credential.id.clone(),
        device: device.id.clone(),
        custody_since: holder.since,
        sequence: previous
            .as_ref()
            .filter(|_| same_custody)
            .map_or(1, |previous| previous.sequence + 1),
        reported_at: now,
        holder_state: HolderStateReport {
            state,
            since,
            reason,
            last_refresh: account
                .holder
                .as_ref()
                .and_then(|holder| holder.last_refresh)
                .filter(|_| held_here),
            access_expires_at: payload
                .and_then(|payload| held::access_expires_at(account.agent, payload)),
        },
        plan: account.telemetry.plan_tier.clone(),
        limits: Vec::new(),
        recent_refresh_token_sha256: model::remember_refresh_token_hash(
            previous
                .as_ref()
                .filter(|_| same_custody)
                .map(|previous| previous.recent_refresh_token_sha256.as_slice())
                .unwrap_or_default(),
            refresh_sha,
        ),
    };
    if let Some(previous) = &previous {
        if same_custody && !status.differs_enough_from(previous) {
            return Ok(false);
        }
    }
    seal(vault, &id, &status.to_bytes()?)?;
    snapshot.statuses.retain(|existing| existing.object_id() != id);
    snapshot.statuses.push(status);
    Ok(true)
}

/// Write the account entry of `shape` with its derived fields recomputed
/// from `credentials` ([`model::derive_account_entry`]): the primary
/// reusable credential's envelope, else the holder-tombstone shape with the
/// compatibility holder, else `active, no credential`. A reusable credential
/// promoted to primary is rewritten too. `base` is the vault's current entry;
/// a removed one starts a new generation that continues its revision.
fn write_account_entry(
    vault: &mut Vault,
    snapshot: &mut VaultSnapshot,
    device: &ThisDevice,
    shape: &Account,
    base: Option<&RegistryVaultPayload>,
    credentials: &[CredentialEntry],
    identity: Option<&AccountIdentity>,
) -> Result<bool> {
    let removed = base.filter(|entry| entry.lifecycle_state() >= EntryState::Retired);
    let derive_base = base.filter(|entry| entry.lifecycle_state() == EntryState::Active);
    let Some((mut next, promoted)) = model::derive_account_entry(
        model::DeriveInput {
            base: derive_base,
            shape,
            credentials,
            identity,
        },
        &device.stamp(),
    ) else {
        return Ok(false);
    };
    if let (Some(removed), Some(meta)) = (removed, next.entry.as_mut()) {
        meta.revision = meta.revision.max(model::account_revision(removed).unwrap_or(0) + 1);
    }
    seal_account_entry(vault, snapshot, &next)?;
    if let Some(promoted) = promoted {
        seal_credential(vault, snapshot, &promoted)?;
    }
    Ok(true)
}

/// The `entry` a re-sealed shareable envelope keeps: the one already in the
/// vault, with its revision advanced when the content changes, so that the
/// reconcile of a push never drops what the vault records of the account.
pub fn carry_entry(
    existing: &RegistryVaultPayload,
    payload: &mut RegistryVaultPayload,
    device: Option<&str>,
) {
    let Some(mut meta) = existing.entry.clone() else {
        return;
    };
    meta.revision += 1;
    meta.updated_at = Utc::now();
    meta.updated_by = device.unwrap_or_default().to_string();
    payload.entry = Some(meta);
}

// ---------------------------------------------------------------------------
// Removing this device's own login
// ---------------------------------------------------------------------------

/// `ah credentials remove` of an account whose vault entry is an account
/// entry of this model (`entry`, the held-entry shape): seal each active
/// credential this device holds as removed, and, when no other device holds
/// an active credential of the account, the account entry as a deletion
/// tombstone with `entry.state = "removed"` (an older release applies it as
/// a removal). Returns whether anything was sealed. Removing a credential
/// another device holds, or an account it holds a credential of, is the
/// account- and credential-level removal of decision Q89 with its
/// confirmation, which this does not do.
pub fn remove_own_credentials(
    vault: &mut Vault,
    existing: &RegistryVaultPayload,
    deleted_at: chrono::DateTime<Utc>,
) -> Result<bool> {
    let Some(device) = vault.read_this_device().ok().map(|device| device.id) else {
        return Ok(false);
    };
    let snapshot = read_snapshot(vault)?;
    let credentials: Vec<CredentialEntry> =
        snapshot.credentials_of(existing).into_iter().cloned().collect();
    let mut sealed = false;
    for credential in credentials.iter().filter(|credential| {
        credential.entry.state == EntryState::Active && credential.is_held_by(&device)
    }) {
        let mut removed = credential.clone();
        removed.entry.state = EntryState::Removed;
        removed.entry.retired_at = Some(deleted_at);
        removed.entry.revision += 1;
        removed.entry.updated_at = Utc::now();
        removed.entry.updated_by = device.clone();
        seal(vault, &removed.object_id(), &removed.to_bytes()?)?;
        sealed = true;
    }
    let held_elsewhere = credentials.iter().any(|credential| {
        credential.entry.state == EntryState::Active && !credential.is_held_by(&device)
    });
    if held_elsewhere {
        return Ok(sealed);
    }
    let mut tombstone = existing.clone();
    tombstone.tombstone = true;
    tombstone.deleted_at = Some(deleted_at);
    tombstone.credential = serde_json::Value::Null;
    tombstone.holder = None;
    tombstone.expires_at = None;
    tombstone.last_refresh = Some(deleted_at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true));
    if let Some(meta) = tombstone.entry.as_mut() {
        meta.state = EntryState::Removed;
        meta.primary_credential = None;
        meta.revision += 1;
        meta.updated_at = Utc::now();
        meta.updated_by = device;
    }
    let id = vault_bridge::registry_object_id(&existing.account.name, &existing.account.agent);
    seal(vault, &id, &tombstone.to_bytes()?)?;
    Ok(true)
}

// ---------------------------------------------------------------------------
// Pulling an account entry (Q76 per credential)
// ---------------------------------------------------------------------------

/// What a pulled account entry of the two-level model (a holder-tombstone
/// shape with `entry`) does to this device's login under the same name:
///
/// - nothing when this device holds one of the account's credentials, or
///   the login is a retired copy or a metadata entry;
/// - a login whose refresh token is one the account records is a **copy**:
///   retired (renamed, never deleted), as today;
/// - a login of another claimed identity is `account_name_taken`: kept and
///   reported, never retired;
/// - a login of the same claimed identity is a separate sign-in: kept, and
///   recorded as a credential of the account by this device's next push;
/// - a login whose identity, or the account's, is unknown is retired only
///   when this device's sync ledger says it may have come from the vault:
///   `previous` (what this vault held under the id before the pull) is an
///   older release's sealed copy of the login, which a release from before
///   Q59 materialized (migration step 7: "a rotating login it materialized
///   from a sealed copy before Q59 ... is a copy: retired as today").
///   Otherwise it is this device's own sign-in, perhaps its only login of
///   the account (a Claude login's identity is always unknown): it is kept,
///   used as before and reported `identity_assertion_required`, never
///   attached and never retired without the operator (migration step 7: a
///   login whose origin the ledger does not record is listed and recorded
///   only when the operator claims it).
///
/// Returns the lines for the pull report: `(retired, warnings)`.
pub async fn apply_held_entry(
    vault: &mut Vault,
    config: &CredentialsConfig,
    entry: &RegistryVaultPayload,
    previous: Option<&RegistryVaultPayload>,
) -> Result<(Vec<String>, Vec<String>)> {
    let mut retired = Vec::new();
    let mut warnings = Vec::new();
    let this_device = this_host_device_id(config);
    let label = label_of(&entry.account.name, entry.account.agent);
    let snapshot = read_snapshot(vault)?;
    let credentials = snapshot.credentials_of(entry);
    if let Some(device) = this_device.as_deref() {
        // This device's own active credential of the name, of whichever
        // creation (one the entry does not list yet, before a concurrent
        // creation is merged), is never read as a copy of itself.
        let holds_one_of_the_name = snapshot.credentials.iter().any(|credential| {
            credential.account.name == entry.account.name
                && credential.account.agent == entry.account.agent
                && credential.entry.state == EntryState::Active
                && credential.is_held_by(device)
        });
        if holds_one_of_the_name
            || credentials.iter().any(|credential| credential.is_held_by(device))
            || entry.holder.as_ref().is_some_and(|holder| holder.device == device)
        {
            return Ok((retired, warnings));
        }
    }
    let registry = load_registry(config).await?;
    let Some(local) = registry
        .find_account_by_name_and_agent(&entry.account.name, &entry.account.agent)
        .cloned()
    else {
        return Ok((retired, warnings));
    };
    if local.status == AccountStatus::Retired || local.is_metadata_entry() || local.holder.is_some()
    {
        return Ok((retired, warnings));
    }
    let Some(holder) = entry.holder.clone() else {
        return Ok((retired, warnings));
    };
    let payload = read_account_credentials(config, &local, None).await.ok();
    let refresh_sha = payload
        .as_ref()
        .and_then(|payload| custody::refresh_token_sha256(local.agent, payload))
        .unwrap_or_default();
    let identity = payload
        .as_ref()
        .map(|payload| model::identity_of(local.agent, payload))
        .unwrap_or_else(|| AccountIdentity::unknown(""));
    let recorded = entry.entry.as_ref().and_then(|meta| meta.identity.clone());
    let hashes = snapshot.recorded_refresh_token_hashes(&entry.account.name, entry.account.agent);
    let copy = !refresh_sha.is_empty() && hashes.contains(&refresh_sha);
    let decision = if copy {
        Some("its refresh token is one the account records (a copy)")
    } else if let Some(recorded) = recorded.as_ref() {
        if identity.conflicts_with(recorded) {
            warnings.push(format!(
                "{label}: {}: this device's login of that name belongs to another provider \
                 account than the vault's; neither is retired or attached (remove it and add it \
                 under another name)",
                model::ACCOUNT_NAME_TAKEN
            ));
            None
        } else if identity.same_claimed_account(recorded) {
            warnings.push(format!(
                "{label}: this device's own sign-in to the account is kept; the next `ah \
                 credentials push` or `sync` records it as a credential of the account"
            ));
            None
        } else {
            unknown_identity_decision(&label, previous, &mut warnings)
        }
    } else {
        unknown_identity_decision(&label, previous, &mut warnings)
    };
    if let Some(why) = decision {
        let renamed = custody::retire_account(config, &local, holder.custody_only()).await?;
        retired.push(format!(
            "{label}: held by device {}; local copy retired because {why} ({} file(s) renamed; \
             `ah credentials remove` deletes it)",
            holder.device_name.as_deref().unwrap_or(&holder.device),
            renamed.len()
        ));
    }
    Ok((retired, warnings))
}

/// The pull decision about a login of this device whose identity, or the
/// account's, is unknown and whose refresh token the account does not
/// record (see [`apply_held_entry`]): the retirement reason when the ledger
/// says this device may have materialized it from an older release's
/// sealed copy (`previous`), else `None` with an
/// `identity_assertion_required` warning.
fn unknown_identity_decision(
    label: &str,
    previous: Option<&RegistryVaultPayload>,
    warnings: &mut Vec<String>,
) -> Option<&'static str> {
    if previous.is_some_and(|previous| !previous.tombstone && previous.is_rotating()) {
        return Some(
            "its identity, or the account's, is unknown and this device's sync ledger records \
             a sealed copy of the login it may have come from",
        );
    }
    warnings.push(format!(
        "{label}: {}: this device's own login of that name is kept and used as before, but \
         not recorded as a credential of the vault's account: its identity, or the account's, \
         is unknown, so only the operator can say it is the same account (or remove it and add \
         it under another name)",
        model::IDENTITY_ASSERTION_REQUIRED
    ));
    None
}

// ---------------------------------------------------------------------------
// Merging concurrent versions (Q71, Q88)
// ---------------------------------------------------------------------------

/// The merge policy of the vault's account, credential and status objects,
/// installed on the sync client ([`ah_vault_sync_client::merge`]).
pub struct EntryMerger {
    device: String,
}

impl EntryMerger {
    /// The merger of the device `device` (its id stamps merged versions).
    pub fn new(device: impl Into<String>) -> Arc<Self> {
        Arc::new(Self {
            device: device.into(),
        })
    }

    fn stamp(&self) -> MergeStamp {
        MergeStamp {
            device: self.device.clone(),
            now: Utc::now(),
        }
    }
}

impl ObjectMerger for EntryMerger {
    fn handles(&self, id: &str) -> bool {
        id.starts_with("acct_")
            || id.starts_with(ah_vault::CREDENTIAL_PREFIX)
            || id.starts_with(ah_vault::CREDENTIAL_STATUS_PREFIX)
    }

    fn on_conflict(&self, id: &str, local: &[u8], remote: &[u8]) -> ConflictDecision {
        if id.starts_with(ah_vault::CREDENTIAL_STATUS_PREFIX) {
            let (Some(local), Some(remote)) = (
                CredentialStatus::parse(local),
                CredentialStatus::parse(remote),
            ) else {
                return ConflictDecision::Default;
            };
            return if model::status_supersedes(&remote, &local) {
                ConflictDecision::Push(local.to_bytes().unwrap_or_default())
            } else {
                ConflictDecision::TakeRemote
            };
        }
        if id.starts_with(ah_vault::CREDENTIAL_PREFIX) {
            let (Some(local), Some(remote)) = (
                CredentialEntry::parse(local),
                CredentialEntry::parse(remote),
            ) else {
                return ConflictDecision::Default;
            };
            // Q69: this device's first claim of a family another device's
            // claim reached the relay with first yields to it, whatever the
            // two clocks stamped as `since`; `publish_own_login` then reads
            // the login as a copy and retires it.
            if model::first_claim_yields(&remote, &local, &self.device) {
                return ConflictDecision::TakeRemote;
            }
            let merged = model::merge_credential_entries(&remote, &local, &self.stamp());
            return if model::same_credential_entry(&merged, &remote) {
                ConflictDecision::TakeRemote
            } else {
                merged.to_bytes().map_or(ConflictDecision::Default, ConflictDecision::Push)
            };
        }
        let (Some(local), Some(remote)) = (
            RegistryVaultPayload::parse(local),
            RegistryVaultPayload::parse(remote),
        ) else {
            return ConflictDecision::Default;
        };
        // Two writes of older releases keep the freshness rule.
        if local.entry.is_none() && remote.entry.is_none() {
            return ConflictDecision::Default;
        }
        let merged = model::merge_account_entries(&remote, &local, &self.stamp());
        if model::same_account_entry(&merged, &remote) && remote.entry.is_some() {
            ConflictDecision::TakeRemote
        } else {
            merged.to_bytes().map_or(ConflictDecision::Default, ConflictDecision::Push)
        }
    }

    fn on_pull(&self, id: &str, local: Option<&[u8]>, remote: &[u8]) -> PullDecision {
        let Some(local) = local else {
            return PullDecision::Install;
        };
        if id.starts_with(ah_vault::CREDENTIAL_STATUS_PREFIX) {
            return match (
                CredentialStatus::parse(local),
                CredentialStatus::parse(remote),
            ) {
                (Some(local), Some(remote))
                    if local.device == remote.device
                        && local.custody_since == remote.custody_since
                        && remote.sequence < local.sequence =>
                {
                    PullDecision::Refuse
                }
                _ => PullDecision::Install,
            };
        }
        if id.starts_with(ah_vault::CREDENTIAL_PREFIX) {
            return match (
                CredentialEntry::parse(local),
                CredentialEntry::parse(remote),
            ) {
                (Some(local), Some(remote)) if remote.entry.revision < local.entry.revision => {
                    PullDecision::Refuse
                }
                _ => PullDecision::Install,
            };
        }
        let (Some(local), Some(remote)) = (
            RegistryVaultPayload::parse(local),
            RegistryVaultPayload::parse(remote),
        ) else {
            return PullDecision::Install;
        };
        match (
            model::account_revision(&local),
            model::account_revision(&remote),
        ) {
            // A lower sealed revision than the one recorded: a replayed old
            // version (the relay's versions are not authenticated).
            (Some(recorded), Some(received)) if received < recorded => PullDecision::Refuse,
            // An older release's write over an entry of this model: merged
            // with it (it cannot lower the lifecycle, and the entry's
            // revision and identity are kept), and the merge is uploaded.
            (Some(_), None) => {
                let merged = model::merge_account_entries(&local, &remote, &self.stamp());
                merged.to_bytes().map_or(PullDecision::Install, PullDecision::InstallThenSeal)
            }
            // Another device's independent creation of the name (both live,
            // another `created`): installed as it is, it would hide this
            // device's credentials of its own creation (and read this
            // device's own login as a copy of its own credential). Merged
            // into one generation, the earlier creation's, and uploaded.
            _ if local.entry.is_some()
                && local.account.created != remote.account.created
                && !local.is_deletion()
                && !remote.is_deletion() =>
            {
                let merged = model::merge_account_entries(&local, &remote, &self.stamp());
                merged.to_bytes().map_or(PullDecision::Install, PullDecision::InstallThenSeal)
            }
            _ => PullDecision::Install,
        }
    }
}

// ---------------------------------------------------------------------------
// After a pull: lifecycle and custody per credential (Q71, Q73, Q89)
// ---------------------------------------------------------------------------

/// Whether a key file of `account` (plain or encrypted) is on this device.
fn key_file_present(config: &CredentialsConfig, account: &Account) -> bool {
    [false, true].iter().any(|encrypted| {
        credential_file_path(config, &account.name, &account.agent, *encrypted)
            .is_ok_and(|path| path.is_file())
    })
}

/// Delete this device's secret of `account` (a credential the vault retired
/// or removed): its key files and refresh journal under the credential-file
/// lock (Q73), then its registry entry, which the next view lists again as
/// a metadata entry when the vault still lists the account.
async fn drop_secret(config: &CredentialsConfig, account: &Account) -> Result<()> {
    let lock = ah_credentials::storage::lock_account_credentials(config, account)
        .await
        .context("lock the credential file")?;
    for encrypted in [false, true] {
        let path = credential_file_path(config, &account.name, &account.agent, encrypted)?;
        match tokio::fs::remove_file(&path).await {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("delete {}", path.display()));
            }
        }
    }
    let _ = held::remove_journal(config, account).await;
    drop(lock);
    let mut registry = load_registry(config).await.context("load the credential registry")?;
    registry.remove_account_by_name_and_agent(&account.name, &account.agent);
    save_registry(config, &registry).await.context("save the credential registry")?;
    Ok(())
}

/// Whether a handover (as its handing device) or an intake (as its target)
/// of `account` is under way on this device: its journal decides, not the
/// lifecycle pass (Q72).
async fn journaled(config: &CredentialsConfig, account: &Account) -> bool {
    model::handover::read_handover_journal(config, &account.name, account.agent)
        .await
        .ok()
        .flatten()
        .is_some()
        || model::handover::read_intake_journal(config, &account.name, account.agent)
            .await
            .ok()
            .flatten()
            .is_some()
}

/// After a pull (and after a local `retire` or `remove`), what the vault
/// says about the credentials whose secret is on this device:
///
/// - a credential the vault retired or removed (its own entry, or its
///   account's, which dominates, Q88) has its secret deleted here: the key
///   file and refresh journal under the lock (Q73, Q89); a holder stops
///   serving it from its next sync;
/// - a credential the vault records as held by **another** device, which
///   reached it neither through a handover under way here, is a custody
///   conflict this device lost (Q71: the earlier claim keeps it): its copy
///   is retired, renamed and never deleted.
///
/// A retired copy (a handover leftover) is kept until the operator removes
/// it (Open Question 5, Option A); an account whose handover or intake
/// journal exists is left to the journal's recovery.
pub async fn apply_lifecycle(
    vault: &mut Vault,
    config: &CredentialsConfig,
) -> Result<BridgeReport> {
    let mut report = BridgeReport::default();
    let Some(device) = this_host_device_id(config) else {
        return Ok(report);
    };
    let snapshot = read_snapshot(vault)?;
    let registry = load_registry(config).await.context("load the credential registry")?;
    for account in &registry.accounts {
        if account.is_metadata_entry()
            || account.status == AccountStatus::Retired
            || !key_file_present(config, account)
            || journaled(config, account).await
        {
            continue;
        }
        let local_ids: Vec<&str> = account
            .credentials
            .iter()
            .filter(|credential| credential.key_path.is_some() && !credential.id.is_empty())
            .map(|credential| credential.id.as_str())
            .collect();
        let records: Vec<&CredentialEntry> = snapshot
            .credentials
            .iter()
            .filter(|credential| {
                credential.account.agent == account.agent
                    && local_ids.contains(&credential.credential.id.as_str())
            })
            .collect();
        let Some(record) = records
            .iter()
            .find(|credential| credential.account.name == account.name)
            .or_else(|| records.first())
            .copied()
        else {
            continue;
        };
        let current = snapshot.current_record(record);
        let merged_away = snapshot
            .account(&record.account.name, record.account.agent)
            .and_then(|entry| entry.entry.as_ref())
            .is_some_and(|meta| meta.merged_into.is_some());
        if merged_away && std::ptr::eq(current, record) {
            // Merged, but the re-recorded credential has not reached this
            // device yet: a merge moves credentials, it never removes them.
            continue;
        }
        let label = label_of(&account.name, account.agent);
        let state = snapshot.effective_state_of(record);
        if state != EntryState::Active {
            if current.is_non_reusable() && !current.is_held_by(&device) {
                continue;
            }
            // An account retired or removed as a whole is applied to a
            // login this device keeps without custody by the pull's
            // deletion tombstone, as before (and reported there); a holder
            // record (the custodian's) outranks that tombstone, so the
            // holder's secret is deleted here.
            let account_state = snapshot
                .account(&current.account.name, current.account.agent)
                .map_or(EntryState::Active, RegistryVaultPayload::lifecycle_state);
            if account_state != EntryState::Active && account.holder.is_none() {
                continue;
            }
            drop_secret(config, account).await?;
            report.removed.push(format!(
                "{label}: credential {} is {} in the vault; its secret is deleted on this device",
                current.credential.label,
                state.as_str()
            ));
            continue;
        }
        if current.is_non_reusable() && !current.is_held_by(&device) {
            let Some(holder) = current.holder.clone() else {
                continue;
            };
            let renamed = custody::retire_account(config, account, holder.custody_only())
                .await
                .with_context(|| format!("retire this device's copy of {label}"))?;
            report.skipped.push(format!(
                "{label}: credential {} is held by {} (the earlier claim keeps it); this \
                 device's copy is retired ({} file(s) renamed, never deleted; `ah credentials \
                 remove` deletes it)",
                current.credential.label,
                holder.device_name.as_deref().unwrap_or(&holder.device),
                renamed.len()
            ));
        }
    }
    Ok(report)
}

// ---------------------------------------------------------------------------
// `ah credentials retire` / `remove` at both levels (Q73, Q89)
// ---------------------------------------------------------------------------

/// What `retire` or `remove` of a selector did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LifecycleCommandOutcome {
    /// The selector names no account of the vault's two-level model (or the
    /// vault cannot be opened for a plain removal): the caller removes the
    /// registry account as before.
    NotInVault,
    /// This device keeps a retired copy of what the selector names: the
    /// copy is deleted first, by the caller's removal of the registry entry,
    /// and nothing else is removed in this run (Q73, Q89).
    RetiredCopy,
    /// Done and reported.
    Done,
}

/// Whether the vault account `entry` is what `selector` names (by name or
/// alias, and by agent when it gives one).
fn selector_names_entry(selector: &model::Selector, entry: &RegistryVaultPayload) -> bool {
    selector.agent.is_none_or(|agent| agent == entry.account.agent)
        && (entry.account.name == selector.account
            || entry.account.aliases.contains(&selector.account))
}

/// The name a holder is shown under.
fn holder_name(holder: &HolderRecord) -> String {
    holder.device_name.clone().unwrap_or_else(|| holder.device.clone())
}

/// `ah credentials retire <SELECTOR>` (`state = retired`) or `ah
/// credentials remove <SELECTOR>` (`state = removed`) of an account of the
/// vault or one credential of it, from any device
/// (`specs/Vault-Account-Credentials-Operations.md` § Retire and remove at
/// both levels): the entries are sealed here and uploaded by the next push
/// or background sync; every holder deletes its secret at its next sync.
/// Destroying a non-reusable credential another device holds asks on a
/// terminal, naming each holder, and without one refuses unless `force`.
pub async fn run_lifecycle_command(
    config: &CredentialsConfig,
    text: &str,
    state: EntryState,
    force: bool,
    json: bool,
) -> Result<LifecycleCommandOutcome> {
    let selector = model::Selector::parse(text).map_err(|error| anyhow!("{error}"))?;
    let verb = if state == EntryState::Retired {
        "retire"
    } else {
        "remove"
    };
    let plain_removal = state == EntryState::Removed && !selector.is_credential();
    let dir = config.storage_dir().context("resolve the credentials directory")?;
    let mut vault = Vault::open(&dir);
    // A store that is not a device of the vault (a copied vault key) keeps
    // no account entries of its own: a removal there is the registry's.
    if !vault.is_initialized() || this_host_device_id(config).is_none() {
        if plain_removal {
            return Ok(LifecycleCommandOutcome::NotInVault);
        }
        bail!(
            "`ah credentials {verb} {text}` acts on the vault's accounts, and this store is not \
             an enrolled device of a vault (`ah login`, or `ah credentials device enroll`); \
             nothing was changed"
        );
    }
    let unlocked = crate::credentials::vault_unlock::try_unlock_vault(
        &mut vault,
        None,
        crate::credentials::vault_unlock::PromptPolicy::IfTerminal,
    )?;
    if unlocked.is_none() {
        if plain_removal {
            return Ok(LifecycleCommandOutcome::NotInVault);
        }
        // `specs/Vault-Account-Registry.md` § Retire and remove (Q73): a
        // locked vault records the retire like a pending removal; the next
        // unlocked push, sync or background pass applies it.
        queue_lifecycle(config, &selector, text, state, force, json).await?;
        return Ok(LifecycleCommandOutcome::Done);
    }
    let outcome = lifecycle_in_vault(
        &mut vault, config, &selector, text, state, force, json, false,
    )
    .await;
    vault.lock();
    outcome
}

/// The ledger of retires (and removals of one credential) asked while the
/// vault was locked, in the credentials directory.
const PENDING_LIFECYCLE_FILE: &str = "pending-lifecycle.json";

/// One `retire` or `remove <account>/<credential>` asked while the vault was
/// locked (`specs/Vault-Account-Registry.md` § Retire and remove: "A locked
/// vault records the retire like a pending removal"). Its confirmation was
/// asked when it was recorded, from this device's view of the vault.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct PendingLifecycle {
    /// The selector as given (`<agent>:<name>[/<credential>]`).
    selector: String,
    /// `retired` or `removed`.
    state: EntryState,
    /// When it was asked.
    requested_at: chrono::DateTime<Utc>,
}

fn pending_lifecycle_path(config: &CredentialsConfig) -> Result<std::path::PathBuf> {
    Ok(config
        .storage_dir()
        .context("resolve the credentials directory")?
        .join(PENDING_LIFECYCLE_FILE))
}

fn read_pending_lifecycle(config: &CredentialsConfig) -> Result<Vec<PendingLifecycle>> {
    let path = pending_lifecycle_path(config)?;
    match std::fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .with_context(|| format!("{} does not parse", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error).with_context(|| format!("read {}", path.display())),
    }
}

async fn write_pending_lifecycle(
    config: &CredentialsConfig,
    pending: &[PendingLifecycle],
) -> Result<()> {
    let path = pending_lifecycle_path(config)?;
    if pending.is_empty() {
        match tokio::fs::remove_file(&path).await {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error).with_context(|| format!("remove {}", path.display())),
        }
    }
    ah_credentials::storage::atomic_write_private_file(&path, &serde_json::to_vec_pretty(pending)?)
        .await
        .with_context(|| format!("write {}", path.display()))
}

/// Record `retire` (or `remove` of one credential) of `selector` while the
/// vault is locked. What it would destroy is read from this device's view of
/// the vault (the registry), so Q73's confirmation is asked now, naming each
/// holder on another device; without a terminal it is refused unless
/// `force`. A selector the view does not list is refused.
async fn queue_lifecycle(
    config: &CredentialsConfig,
    selector: &model::Selector,
    text: &str,
    state: EntryState,
    force: bool,
    json: bool,
) -> Result<()> {
    use std::io::Write as _;
    let verb = if state == EntryState::Retired {
        "retire"
    } else {
        "remove"
    };
    let this_device = this_host_device_id(config);
    let registry = load_registry(config).await.context("load the credential registry")?;
    let matching: Vec<&Account> = registry
        .accounts
        .iter()
        .filter(|account| {
            account.vault.as_ref().is_some_and(|view| view.in_vault)
                && selector.agent.is_none_or(|agent| agent == account.agent)
                && (account.name == selector.account || account.has_alias(&selector.account))
        })
        .collect();
    let chosen: Vec<&LocalCredential> = matching
        .iter()
        .flat_map(|account| account.credentials.iter())
        .filter(|credential| match &selector.credential {
            None => true,
            Some(wanted) => credential.label == *wanted || credential.id == *wanted,
        })
        .collect();
    if matching.is_empty() || (selector.is_credential() && chosen.is_empty()) {
        bail!(
            "the vault is locked, and this device's view of it lists nothing that `{text}` names \
             (`ah credentials list`; unlock the vault and `ah credentials pull` first when another \
             device recorded it); nothing was changed"
        );
    }
    let holders: BTreeSet<String> = chosen
        .iter()
        .filter(|credential| {
            credential.kind == CredentialReuse::NonReusable
                && credential.state == EntryState::Active
        })
        .filter_map(|credential| credential.holder.as_ref())
        .filter(|holder| Some(holder.device.as_str()) != this_device.as_deref())
        .map(holder_name)
        .collect();
    if !holders.is_empty() && !force {
        let names = holders.iter().cloned().collect::<Vec<_>>().join(", ");
        match confirm_on_terminal(
            &format!(
                "`{text}`: the login is held by {names}. The vault is locked, so the {verb} is \
                 recorded here and applied by the next unlocked push, sync or background sync; \
                 it then deletes the login there at its next sync, and it cannot be restored \
                 without a new sign-in."
            ),
            &format!(
                "{} {text}?",
                if state == EntryState::Retired {
                    "Retire"
                } else {
                    "Remove"
                }
            ),
        )? {
            Confirmation::Yes => {}
            Confirmation::Declined => bail!("declined; nothing was changed"),
            Confirmation::NoTerminal => bail!(
                "`ah credentials {verb} {text}` destroys a login held by {names}, which needs a \
                 confirmation on a terminal; pass --force to {verb} it without one (nothing was \
                 changed)"
            ),
        }
    }
    let mut pending = read_pending_lifecycle(config)?;
    pending.retain(|queued| !(queued.selector == text && queued.state == state));
    pending.push(PendingLifecycle {
        selector: text.to_string(),
        state,
        requested_at: Utc::now(),
    });
    write_pending_lifecycle(config, &pending).await?;
    let mut out = std::io::stdout().lock();
    if json {
        writeln!(
            out,
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "action": "pending",
                "selector": text,
                "state": state,
                "holders": holders,
            }))?
        )?;
    } else {
        writeln!(
            out,
            "The vault is locked: `{verb} {text}` is recorded on this device and applied by the \
             next unlocked `ah credentials push`, `sync` or background sync."
        )?;
    }
    Ok(())
}

/// Apply the retires and removals of one credential recorded while the vault
/// was locked ([`queue_lifecycle`]), with `vault` unlocked. Each was
/// confirmed when it was recorded. One whose selector no longer names
/// anything is dropped; one that fails stays queued. Returns the lines for
/// the report.
pub async fn apply_pending_lifecycle(
    vault: &mut Vault,
    config: &CredentialsConfig,
) -> Result<Vec<String>> {
    let pending = read_pending_lifecycle(config)?;
    if pending.is_empty() {
        return Ok(Vec::new());
    }
    let mut lines = Vec::new();
    let mut kept = Vec::new();
    for queued in pending {
        let Ok(selector) = model::Selector::parse(&queued.selector) else {
            lines.push(format!("{}: not a selector; dropped", queued.selector));
            continue;
        };
        match lifecycle_in_vault(
            vault,
            config,
            &selector,
            &queued.selector,
            queued.state,
            true,
            false,
            true,
        )
        .await
        {
            Ok(_) => lines.push(format!(
                "{}: the {} recorded while the vault was locked is applied",
                queued.selector,
                if queued.state == EntryState::Retired {
                    "retire"
                } else {
                    "removal"
                }
            )),
            // `lifecycle_in_vault`'s refusal of a selector that names
            // nothing ("no account of the vault matches", "no credential of
            // the vault matches"); any other failure keeps it queued.
            Err(error) if format!("{error:#}").contains("of the vault matches `") => {
                lines.push(format!(
                    "{}: the {} recorded while the vault was locked names nothing now; dropped",
                    queued.selector,
                    if queued.state == EntryState::Retired {
                        "retire"
                    } else {
                        "removal"
                    }
                ))
            }
            Err(error) => {
                lines.push(format!(
                    "{}: the {} recorded while the vault was locked is not applied yet: {error:#}",
                    queued.selector,
                    if queued.state == EntryState::Retired {
                        "retire"
                    } else {
                        "removal"
                    }
                ));
                kept.push(queued);
            }
        }
    }
    write_pending_lifecycle(config, &kept).await?;
    Ok(lines)
}

#[allow(clippy::too_many_arguments)]
async fn lifecycle_in_vault(
    vault: &mut Vault,
    config: &CredentialsConfig,
    selector: &model::Selector,
    text: &str,
    state: EntryState,
    force: bool,
    json: bool,
    quiet: bool,
) -> Result<LifecycleCommandOutcome> {
    use std::io::Write as _;
    let (verb, done) = if state == EntryState::Retired {
        ("retire", "retired")
    } else {
        ("remove", "removed")
    };
    let device = ThisDevice::read(vault, config)
        .ok_or_else(|| anyhow!("this store is not a device of the vault; nothing was changed"))?;
    let mut snapshot = read_snapshot(vault)?;
    let targets: Vec<RegistryVaultPayload> = snapshot
        .accounts
        .iter()
        .filter(|entry| {
            entry.entry.is_some()
                && entry.lifecycle_state() != EntryState::Removed
                && selector_names_entry(selector, entry)
        })
        .cloned()
        .collect();
    if targets.is_empty() {
        if state == EntryState::Removed && !selector.is_credential() {
            return Ok(LifecycleCommandOutcome::NotInVault);
        }
        bail!(
            "no account of the vault matches `{text}` (`ah credentials list` shows them; `ah \
             credentials pull` first when another device recorded it); nothing was changed"
        );
    }

    // A retired copy here is deleted first, and nothing else in this run.
    if state == EntryState::Removed {
        let registry = load_registry(config).await.context("load the credential registry")?;
        for entry in &targets {
            let Some(local) = registry
                .find_account_by_name_and_agent(&entry.account.name, &entry.account.agent)
                .filter(|local| {
                    local.status == AccountStatus::Retired && !local.is_metadata_entry()
                })
            else {
                continue;
            };
            let of_this_credential = match &selector.credential {
                None => true,
                Some(wanted) => snapshot.credentials_of(entry).into_iter().any(|credential| {
                    (credential.credential.label == *wanted || credential.credential.id == *wanted)
                        && (local.credentials.iter().any(|own| own.id == credential.credential.id)
                            || credential.holder.as_ref().zip(local.holder.as_ref()).is_some_and(
                                |(holder, retired_for)| holder.device == retired_for.device,
                            ))
                }),
            };
            if of_this_credential {
                return Ok(LifecycleCommandOutcome::RetiredCopy);
            }
        }
    }

    // What the selector names.
    let mut plan: Vec<(
        RegistryVaultPayload,
        Vec<CredentialEntry>,
        Vec<CredentialEntry>,
    )> = Vec::new();
    for entry in targets {
        let credentials: Vec<CredentialEntry> = snapshot
            .credentials_of(&entry)
            .into_iter()
            .filter(|credential| credential.entry.state != EntryState::Removed)
            .cloned()
            .collect();
        let chosen: Vec<CredentialEntry> = match &selector.credential {
            None => credentials.clone(),
            Some(wanted) => credentials
                .iter()
                .filter(|credential| {
                    credential.credential.label == *wanted || credential.credential.id == *wanted
                })
                .cloned()
                .collect(),
        };
        if selector.is_credential() && chosen.is_empty() {
            continue;
        }
        plan.push((entry, credentials, chosen));
    }
    if plan.is_empty() {
        bail!(
            "no credential of the vault matches `{text}` (`ah credentials list` shows each \
             account's credentials by label); nothing was changed"
        );
    }

    // Q73's confirmation, per holder on another device.
    let holders = model::holders_elsewhere(
        plan.iter().flat_map(|(_, _, chosen)| chosen.iter()),
        Some(&device.id),
    );
    if !holders.is_empty() && !force {
        let names = holders.iter().map(holder_name).collect::<Vec<_>>().join(", ");
        match confirm_on_terminal(
            &format!(
                "`{text}`: the login is held by {names}. {verb_cap} it there at its next sync; it \
                 cannot be restored without a new sign-in.",
                verb_cap = if state == EntryState::Retired {
                    "Retiring it deletes"
                } else {
                    "Removing it deletes"
                }
            ),
            &format!(
                "{} {text}?",
                if state == EntryState::Retired {
                    "Retire"
                } else {
                    "Remove"
                }
            ),
        )? {
            Confirmation::Yes => {}
            Confirmation::Declined => bail!("declined; nothing was changed"),
            Confirmation::NoTerminal => bail!(
                "`ah credentials {verb} {text}` destroys a login held by {names}, which needs a \
                 confirmation on a terminal; pass --force to {verb} it without one (nothing was \
                 changed)"
            ),
        }
    }

    // The writes.
    let stamp = device.stamp();
    let mut accounts = Vec::new();
    let mut credentials_done = Vec::new();
    for (entry, credentials, chosen) in &plan {
        let label = label_of(&entry.account.name, entry.account.agent);
        accounts.push(label.clone());
        let mut all = credentials.clone();
        for credential in chosen {
            let next = model::credential_with_state(credential, state, &stamp);
            seal_credential(vault, &mut snapshot, &next)?;
            if state == EntryState::Removed {
                let status = snapshot
                    .statuses
                    .iter()
                    .filter(|status| {
                        status.account.name == credential.account.name
                            && status.account.agent == credential.account.agent
                            && status.credential_id == credential.credential.id
                    })
                    .max_by_key(|status| (status.sequence, status.reported_at))
                    .cloned();
                if let Some(status) = status.filter(|status| status.holder_state.state != "removed")
                {
                    let removed = model::removed_status(&status, stamp.now);
                    let id = removed.object_id();
                    seal(vault, &id, &removed.to_bytes()?)?;
                    snapshot.statuses.retain(|known| known.object_id() != id);
                    snapshot.statuses.push(removed);
                }
            }
            all.retain(|known| known.credential.id != next.credential.id);
            all.push(next);
            credentials_done.push(format!("{label}/{}", credential.credential.label));
        }
        if selector.is_credential() {
            let identity = entry.entry.as_ref().and_then(|meta| meta.identity.clone());
            write_account_entry(
                vault,
                &mut snapshot,
                &device,
                &entry.to_account(),
                Some(entry),
                &all,
                identity.as_ref(),
            )?;
        } else {
            let next = model::account_with_state(entry, state, &stamp);
            seal_account_entry(vault, &mut snapshot, &next)?;
        }
    }

    // This device's own secrets of what was retired or removed.
    let applied = apply_lifecycle(vault, config).await?;
    if !selector.is_credential() {
        // No device keeps a secret of a retired or removed account: a login
        // of it here that the vault had not recorded yet goes too.
        let registry = load_registry(config).await.context("load the credential registry")?;
        for (entry, _, _) in &plan {
            if let Some(local) = registry
                .find_account_by_name_and_agent(&entry.account.name, &entry.account.agent)
                .filter(|local| {
                    !local.is_metadata_entry()
                        && local.status != AccountStatus::Retired
                        && key_file_present(config, local)
                })
                .cloned()
            {
                drop_secret(config, &local).await?;
            }
        }
    }
    let view = refresh_view(vault, config).await?;
    drop(view);

    let holder_names: Vec<String> = holders.iter().map(holder_name).collect();
    if quiet {
        return Ok(LifecycleCommandOutcome::Done);
    }
    let mut out = std::io::stdout().lock();
    if json {
        writeln!(
            out,
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "action": done,
                "selector": text,
                "accounts": accounts,
                "credentials": credentials_done,
                "holders": holder_names,
                "removed": (state == EntryState::Removed && !selector.is_credential())
                    .then(|| selector.account.clone()),
                "vault_removal": "tombstoned",
                "deleted_here": applied.removed,
            }))?
        )?;
    } else {
        for line in &credentials_done {
            writeln!(
                out,
                "{} {line}",
                if state == EntryState::Retired {
                    "Retired"
                } else {
                    "Removed"
                }
            )?;
        }
        if !selector.is_credential() {
            for account in &accounts {
                writeln!(
                    out,
                    "{} account {account}",
                    if state == EntryState::Retired {
                        "Retired"
                    } else {
                        "Removed"
                    }
                )?;
            }
        }
        if !holder_names.is_empty() {
            writeln!(
                out,
                "{} delete(s) the secret at the next sync.",
                holder_names.join(", ")
            )?;
        }
        writeln!(
            out,
            "The next push or background sync records it in the vault for every device."
        )?;
    }
    Ok(LifecycleCommandOutcome::Done)
}

/// Refuse `ah credentials remove` of `account`, a retired copy on this
/// device, while a handover of it from this device is under way: the
/// retired copy is the restorable copy until the target takes the login
/// (Q72: refused while the entry is `handover-pending` from this device
/// or its handover journal exists).
pub async fn refuse_retired_copy_removal(
    config: &CredentialsConfig,
    account: &Account,
) -> Result<()> {
    let label = label_of(&account.name, account.agent);
    // Fail closed: a journal that cannot be read or parsed still marks a
    // handover under way.
    let journal_present =
        model::handover::handover_journal_path(config, &account.name, account.agent)
            .map_or(true, |path| path.exists())
            || model::handover::read_handover_journal(config, &account.name, account.agent)
                .await
                .map_or(true, |journal| journal.is_some());
    if journal_present {
        bail!(
            "{label}: a handover of this login from this device is under way (its journal is \
             next to the key file); the retired copy is the restorable copy until the target \
             takes the login, so it is not removed (nothing was changed)"
        );
    }
    let Some(device) = this_host_device_id(config) else {
        return Ok(());
    };
    let dir = config.storage_dir().context("resolve the credentials directory")?;
    let mut vault = Vault::open(&dir);
    if !vault.is_initialized()
        || crate::credentials::vault_unlock::try_unlock_vault(
            &mut vault,
            None,
            crate::credentials::vault_unlock::PromptPolicy::Never,
        )
        .ok()
        .flatten()
        .is_none()
    {
        return Ok(());
    }
    let snapshot = read_snapshot(&mut vault);
    vault.lock();
    let pending = snapshot?.credentials.iter().any(|credential| {
        credential.account.name == account.name
            && credential.account.agent == account.agent
            && credential.holder.as_ref().is_some_and(|holder| {
                holder.custody == Some(HolderCustody::HandoverPending)
                    && holder.handover_from.as_deref() == Some(device.as_str())
            })
    });
    if pending {
        bail!(
            "{label}: the vault records a handover of this login from this device that the \
             target has not taken yet; the retired copy is the restorable copy until it does, so \
             it is not removed (nothing was changed)"
        );
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// `ah credentials merge <ACCOUNT> --into <ACCOUNT>` (Q82 rule 5)
// ---------------------------------------------------------------------------

/// The one account entry of the vault `text` (an account selector) names.
/// `allow_merged`: an entry already merged away is accepted (a merge being
/// resumed).
fn one_account(
    snapshot: &VaultSnapshot,
    text: &str,
    allow_merged: bool,
) -> Result<RegistryVaultPayload> {
    let selector = model::Selector::parse(text).map_err(|error| anyhow!("{error}"))?;
    if selector.is_credential() {
        bail!("`{text}` names a credential; `merge` takes two accounts (`<agent>:<name>`)");
    }
    // An account's own name wins over an alias (after a merge the old name
    // is the target's alias and the absorbed entry's name).
    let named = |entry: &&RegistryVaultPayload| {
        entry.entry.is_some() && selector_names_entry(&selector, entry)
    };
    let exact = snapshot.accounts.iter().filter(named).any(|entry| {
        entry.account.name == selector.account
            && (entry.lifecycle_state() != EntryState::Removed
                || (allow_merged
                    && entry.entry.as_ref().is_some_and(|meta| meta.merged_into.is_some())))
    });
    let found: Vec<&RegistryVaultPayload> = snapshot
        .accounts
        .iter()
        .filter(named)
        .filter(|entry| !exact || entry.account.name == selector.account)
        .filter(|entry| {
            entry.lifecycle_state() != EntryState::Removed
                || (allow_merged
                    && entry.entry.as_ref().is_some_and(|meta| meta.merged_into.is_some()))
        })
        .collect();
    match found.as_slice() {
        [one] => Ok((*one).clone()),
        [] => bail!(
            "no account of the vault matches `{text}` (`ah credentials list` shows them); \
             nothing was changed"
        ),
        _ => bail!(
            "`{text}` names accounts of several agents; name one (`<agent>:<name>`); nothing was \
             changed"
        ),
    }
}

/// `ah credentials merge <ABSORBED> --into <TARGET>`: the operator's merge of
/// two accounts of one identity (Q82 rule 5). Refused when both identities
/// come from claims and differ; needs the operator's assertion (a terminal,
/// or `--same-account`) when either does not. Each write is idempotent, so
/// an interrupted merge is completed by running it again. The entries are
/// uploaded by the next push or background sync.
pub async fn run_merge_command(
    config: &CredentialsConfig,
    absorbed: &str,
    into: &str,
    same_account: bool,
    json: bool,
) -> Result<()> {
    use std::io::Write as _;
    let dir = config.storage_dir().context("resolve the credentials directory")?;
    let mut vault = Vault::open(&dir);
    if !vault.is_initialized() {
        bail!("`ah credentials merge` acts on the vault's accounts, and this device has no vault");
    }
    crate::credentials::vault_unlock::try_unlock_vault(
        &mut vault,
        None,
        crate::credentials::vault_unlock::PromptPolicy::IfTerminal,
    )?
    .ok_or_else(|| {
        anyhow!(
            "the vault is locked: unlock it (`ah credentials unlock`, or AH_VAULT_PASSPHRASE) and \
             run the merge again; nothing was changed"
        )
    })?;
    let result = merge_in_vault(&mut vault, config, absorbed, into, same_account).await;
    vault.lock();
    let (absorbed_label, target_label, moved) = result?;
    let mut out = std::io::stdout().lock();
    if json {
        writeln!(
            out,
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "action": "merged",
                "account": absorbed_label,
                "into": target_label,
                "credentials": moved,
            }))?
        )?;
    } else {
        writeln!(
            out,
            "Merged {absorbed_label} into {target_label} ({} credential(s) re-recorded); its name \
             is now an alias of {target_label}. The next push or background sync records it in \
             the vault for every device.",
            moved.len()
        )?;
    }
    Ok(())
}

async fn merge_in_vault(
    vault: &mut Vault,
    config: &CredentialsConfig,
    absorbed: &str,
    into: &str,
    same_account: bool,
) -> Result<(String, String, Vec<String>)> {
    let device = ThisDevice::read(vault, config)
        .ok_or_else(|| anyhow!("this store is not a device of the vault; nothing was changed"))?;
    let mut snapshot = read_snapshot(vault)?;
    let absorbed_entry = one_account(&snapshot, absorbed, true)?;
    let target_entry = one_account(&snapshot, into, false)?;
    let absorbed_label = label_of(&absorbed_entry.account.name, absorbed_entry.account.agent);
    let target_label = label_of(&target_entry.account.name, target_entry.account.agent);
    let absorbed_credentials: Vec<CredentialEntry> =
        snapshot.credentials_of(&absorbed_entry).into_iter().cloned().collect();
    let target_credentials: Vec<CredentialEntry> =
        snapshot.credentials_of(&target_entry).into_iter().cloned().collect();
    let sides = model::MergeSides {
        absorbed: &absorbed_entry,
        absorbed_credentials: &absorbed_credentials,
        target: &target_entry,
        target_credentials: &target_credentials,
    };
    let needs_assertion = model::merge_requirements(sides)
        .map_err(|refusal| anyhow!("{}: {}", refusal.code(), refusal.message()))?;
    if needs_assertion && !same_account {
        match confirm_on_terminal(
            &format!(
                "The identity of {absorbed_label}, or of {target_label}, is not read from a \
                 credential's claims, so Agent Harbor cannot tell that they are one provider \
                 account. A merge pools their limits, caps and selection."
            ),
            &format!("Are {absorbed_label} and {target_label} one account?"),
        )? {
            Confirmation::Yes => {}
            Confirmation::Declined => bail!("declined; nothing was changed"),
            Confirmation::NoTerminal => bail!(
                "{}: the identity of {absorbed_label} or {target_label} is not known, so the \
                 merge needs the operator's assertion: run it on a terminal, or pass \
                 --same-account (nothing was changed)",
                model::IDENTITY_ASSERTION_REQUIRED
            ),
        }
    }
    let plan = model::plan_merge(sides, &target_entry.to_account(), &device.stamp());
    let moved: Vec<String> = plan
        .credentials
        .iter()
        .map(|credential| format!("{target_label}/{}", credential.credential.label))
        .collect();
    // In the order of Q82 rule 5: the credentials, the target, the absorbed.
    for credential in &plan.credentials {
        seal_credential(vault, &mut snapshot, credential)?;
    }
    if let Some(target) = &plan.target {
        seal_account_entry(vault, &mut snapshot, target)?;
    }
    if let Some(tombstone) = &plan.absorbed {
        seal_account_entry(vault, &mut snapshot, tombstone)?;
    }
    refresh_view(vault, config).await?;
    Ok((absorbed_label, target_label, moved))
}

// ---------------------------------------------------------------------------
// Minting a credential in an existing account (Q85)
// ---------------------------------------------------------------------------

/// What `add`, `mint`, `login` and `import` find under the account name
/// they were given, before anything is acquired or stored.
#[derive(Debug, Clone)]
pub enum MintTarget {
    /// No active account of that name: the command creates one.
    New,
    /// An active account of the vault with no credential of it on this
    /// device: the command mints a credential in it.
    Existing(Box<ExistingAccount>),
    /// This device already stores a login of the account.
    HeldHere,
}

/// What the vault records of an account a credential is minted in.
#[derive(Debug, Clone)]
pub struct ExistingAccount {
    /// The account name.
    pub name: String,
    /// The account's agent.
    pub agent: AgentSoftware,
    /// The account's identity.
    pub identity: Option<AccountIdentity>,
    /// Whether the account has an active credential.
    pub has_active_credential: bool,
    /// Every refresh-token hash the account records (Q84).
    pub recorded_hashes: BTreeSet<String>,
    /// This device's registry entry of the account (a metadata entry), if
    /// any.
    pub registry_entry: Option<Account>,
}

impl ExistingAccount {
    fn label(&self) -> String {
        label_of(&self.name, self.agent)
    }
}

/// What the account `name` of `agent` is to a command that adds a login
/// under it ([`MintTarget`]). The vault is read without a prompt
/// (AH_VAULT_PASSPHRASE, `vault_passphrase`, the keystore); without it, this
/// device's view of the vault in its registry decides.
///
/// A credential minted in an existing account is written to the account's
/// own key path (`keys/<name>/<agent>.json`; implementation note 1 of
/// `specs/Vault-Account-Credentials.md`), so an existing account whose key
/// file is already on this device, though this device is not recorded as
/// holding it (a retired copy not yet deleted, a key file the registry
/// does not list), is refused before any sign-in: a second credential of one
/// account on one device never overwrites the first one's key file.
pub async fn mint_target(
    config: &CredentialsConfig,
    name: &str,
    agent: AgentSoftware,
    vault_passphrase: Option<String>,
) -> Result<MintTarget> {
    let target = classify_mint_target(config, name, agent, vault_passphrase).await?;
    if matches!(target, MintTarget::Existing(_))
        && key_file_present(config, &Account::new(name.to_string(), agent))
    {
        bail!(
            "a key file of {} is already on this device, and this release keeps one credential \
             of an account per device; nothing was signed in or stored (run `ah credentials \
             list` to see whose it is, and `ah credentials remove {}` to delete a copy this \
             device should not keep)",
            label_of(name, agent),
            label_of(name, agent)
        );
    }
    Ok(target)
}

async fn classify_mint_target(
    config: &CredentialsConfig,
    name: &str,
    agent: AgentSoftware,
    vault_passphrase: Option<String>,
) -> Result<MintTarget> {
    let registry = load_registry(config).await.context("load the credential registry")?;
    let local = registry.find_account_by_name_and_agent(name, &agent).cloned();
    if let Some(local) = &local {
        if !local.is_metadata_entry()
            && local.status != AccountStatus::Retired
            && key_file_present(config, local)
        {
            return Ok(MintTarget::HeldHere);
        }
    }
    let dir = config.storage_dir().context("resolve the credentials directory")?;
    let mut vault = Vault::open(&dir);
    if vault.is_initialized()
        && crate::credentials::vault_unlock::try_unlock_vault(
            &mut vault,
            vault_passphrase,
            crate::credentials::vault_unlock::PromptPolicy::Never,
        )
        .ok()
        .flatten()
        .is_some()
    {
        let snapshot = read_snapshot(&mut vault);
        vault.lock();
        let snapshot = snapshot?;
        if let Some(entry) = snapshot
            .account(name, agent)
            .filter(|entry| entry.lifecycle_state() == EntryState::Active)
            .filter(|entry| entry.entry.is_some() || entry.tombstone)
        {
            let credentials = snapshot.credentials_of(entry);
            return Ok(MintTarget::Existing(Box::new(ExistingAccount {
                name: name.to_string(),
                agent,
                identity: entry.entry.as_ref().and_then(|meta| meta.identity.clone()),
                has_active_credential: credentials.iter().any(|credential| {
                    snapshot.effective_state_of(credential) == EntryState::Active
                }) || (entry.entry.is_none() && entry.is_holder_tombstone()),
                recorded_hashes: snapshot.recorded_refresh_token_hashes(name, agent),
                registry_entry: local.clone(),
            })));
        }
        return Ok(MintTarget::New);
    }
    // No vault to read: this device's view of it.
    match local.filter(|local| {
        local.is_metadata_entry()
            && local.vault.as_ref().is_some_and(|view| view.state == EntryState::Active)
    }) {
        Some(local) => {
            let mut hashes: BTreeSet<String> = local
                .credentials
                .iter()
                .flat_map(|credential| {
                    [
                        credential.family_sha256.clone(),
                        credential
                            .holder
                            .as_ref()
                            .map(|holder| holder.handed_over_refresh_token_sha256.clone())
                            .unwrap_or_default(),
                    ]
                })
                .collect();
            hashes.remove("");
            Ok(MintTarget::Existing(Box::new(ExistingAccount {
                name: name.to_string(),
                agent,
                identity: local.vault.as_ref().and_then(|view| view.identity.clone()),
                has_active_credential: local
                    .credentials
                    .iter()
                    .any(|credential| credential.state == EntryState::Active),
                recorded_hashes: hashes,
                registry_entry: Some(local),
            })))
        }
        None => Ok(MintTarget::New),
    }
}

/// Refuse `payload`, a login this device is about to store in place of its
/// own credential of `(name, agent)` (a re-mint), when its refresh token is
/// one another credential of the account records: a copy of another
/// device's credential never replaces this device's (Q84,
/// `refresh_token_shared`). Without a vault to read nothing is compared.
pub async fn refuse_copy_of_another_credential(
    config: &CredentialsConfig,
    name: &str,
    agent: AgentSoftware,
    payload: &serde_json::Value,
    vault_passphrase: Option<String>,
) -> Result<()> {
    let Some(sha) = custody::refresh_token_sha256(agent, payload) else {
        return Ok(());
    };
    let Some(device) = this_host_device_id(config) else {
        return Ok(());
    };
    let dir = config.storage_dir().context("resolve the credentials directory")?;
    let mut vault = Vault::open(&dir);
    if !vault.is_initialized()
        || crate::credentials::vault_unlock::try_unlock_vault(
            &mut vault,
            vault_passphrase,
            crate::credentials::vault_unlock::PromptPolicy::Never,
        )
        .ok()
        .flatten()
        .is_none()
    {
        return Ok(());
    }
    let snapshot = read_snapshot(&mut vault);
    vault.lock();
    let snapshot = snapshot?;
    let credentials: Vec<CredentialEntry> = snapshot
        .credentials
        .iter()
        .filter(|credential| credential.account.name == name && credential.account.agent == agent)
        .cloned()
        .collect();
    if let Some(copied) = credential_recording(&snapshot, &credentials, &sha, &device) {
        bail!(
            "{}: the login's refresh token is one {} records for credential {} (a copy of it, \
             never a credential of this device); nothing was stored",
            model::REFRESH_TOKEN_SHARED,
            label_of(name, agent),
            copied.credential.label
        );
    }
    Ok(())
}

/// Refuse a new account whose identity, read from claims, is that of
/// another active account of the agent (Q82 rule 2): one account is never
/// split in two, and its limits never counted twice.
pub async fn refuse_new_account_of_existing_identity(
    config: &CredentialsConfig,
    name: &str,
    agent: AgentSoftware,
    payload: &serde_json::Value,
    vault_passphrase: Option<String>,
) -> Result<()> {
    let identity = model::identity_of(agent, payload);
    if identity.source != IdentitySource::Claims {
        return Ok(());
    }
    let mut others: Vec<(String, Option<AccountIdentity>)> = Vec::new();
    let dir = config.storage_dir().context("resolve the credentials directory")?;
    let mut vault = Vault::open(&dir);
    if vault.is_initialized()
        && crate::credentials::vault_unlock::try_unlock_vault(
            &mut vault,
            vault_passphrase,
            crate::credentials::vault_unlock::PromptPolicy::Never,
        )
        .ok()
        .flatten()
        .is_some()
    {
        let snapshot = read_snapshot(&mut vault);
        vault.lock();
        for entry in snapshot?.accounts {
            if entry.account.agent == agent
                && entry.account.name != name
                && entry.lifecycle_state() == EntryState::Active
            {
                others.push((
                    entry.account.name.clone(),
                    entry.entry.as_ref().and_then(|meta| meta.identity.clone()),
                ));
            }
        }
    } else {
        let registry = load_registry(config).await.context("load the credential registry")?;
        for account in &registry.accounts {
            if account.agent == agent
                && account.name != name
                && account.vault.as_ref().is_some_and(|view| view.state == EntryState::Active)
            {
                others.push((
                    account.name.clone(),
                    account.vault.as_ref().and_then(|view| view.identity.clone()),
                ));
            }
        }
    }
    if let Some(existing) = model::account_with_same_identity(
        &identity,
        others.iter().map(|(name, identity)| (name.as_str(), identity.as_ref())),
    ) {
        bail!(
            "{}: this login is a sign-in to the provider account the vault records as '{existing}' \
             ({}:{existing}); mint it in that account (`ah credentials add {} {existing}`) \
             instead of a second account under another name (nothing was stored)",
            model::ACCOUNT_EXISTS_UNDER_OTHER_NAME,
            agent.cli_arg(),
            agent.cli_arg()
        );
    }
    Ok(())
}

/// What the operator granted for attaching a login to an existing account.
#[derive(Debug, Clone)]
pub struct AttachAuthorization {
    /// The login's identity, read from its claims.
    pub identity: AccountIdentity,
    /// SHA-256 of its refresh token (empty when it is not read).
    pub refresh_sha: String,
    /// The operator asserted that it is the account's (Q82 rule 3).
    pub asserted: bool,
}

/// Check `payload`, a login of `existing.agent` minted by `minted_by`,
/// against `existing` before anything is stored (Q85, "Attaching the new
/// credential", steps 1-2): a mismatched identity or a recorded refresh
/// token is refused; an import into an account that already has a
/// credential asks on a terminal whether it was signed in on this device
/// (refused without one, `import_into_existing_account`); an unknown
/// identity on either side needs the assertion (a terminal prompt, or
/// `same_account`).
pub fn authorize_attach(
    existing: &ExistingAccount,
    payload: &serde_json::Value,
    minted_by: MintedBy,
    same_account: bool,
) -> Result<AttachAuthorization> {
    let label = existing.label();
    if !held::is_single_holder_login(existing.agent, None, payload) {
        bail!(
            "{label} is an existing account, and the login is a shareable credential (an API \
             key, a setup token or a Google login); this release mints only sign-ins (rotating \
             logins) into an existing account. Add it under another name (nothing was stored)"
        );
    }
    let identity = model::identity_of(existing.agent, payload);
    let refresh_sha = custody::refresh_token_sha256(existing.agent, payload).unwrap_or_default();
    let requirements = model::attach_requirements(
        model::AccountSide {
            identity: existing.identity.as_ref(),
            has_active_credential: existing.has_active_credential,
            recorded_hashes: &existing.recorded_hashes,
        },
        model::NewCredential {
            identity: &identity,
            refresh_token_sha256: &refresh_sha,
            minted_by,
        },
    )
    .map_err(|refusal| anyhow!("{}: {label}: {}", refusal.code(), refusal.message()))?;
    if requirements.signed_in_here_confirmation {
        match confirm_on_terminal(
            &format!(
                "{label} already has a credential. Agent Harbor did not see this login signed \
                 in, and a copy of another device's credential would be a second holder of its \
                 refresh token, which the provider answers by revoking it. Answer yes only if you \
                 signed in with the agent on this device yourself."
            ),
            "Was this login signed in on this device (not copied from another device)?",
        )? {
            Confirmation::Yes => {}
            Confirmation::Declined => bail!("declined; nothing was stored"),
            Confirmation::NoTerminal => bail!(
                "{}: {label} already has a credential, and importing a login into it needs your \
                 confirmation on a terminal that it was signed in on this device. `ah \
                 credentials add {} {}` runs the sign-in itself and needs none (nothing was \
                 stored)",
                model::IMPORT_INTO_EXISTING_ACCOUNT,
                existing.agent.cli_arg(),
                existing.name
            ),
        }
    }
    let mut asserted = false;
    if requirements.identity_assertion {
        if same_account {
            asserted = true;
        } else {
            match confirm_on_terminal(
                &format!(
                    "The identity of {label}, or of this login, is not read from claims, so Agent \
                     Harbor cannot tell that the login is a sign-in to that account. A login of \
                     another account would be used, and limited, as this one."
                ),
                &format!("Is this login a sign-in to {label}?"),
            )? {
                Confirmation::Yes => asserted = true,
                Confirmation::Declined => bail!("declined; nothing was stored"),
                Confirmation::NoTerminal => bail!(
                    "{}: the identity of {label}, or of this login, is not known, so attaching \
                     it needs the operator's assertion: run the command on a terminal, or pass \
                     --same-account (nothing was stored)",
                    model::IDENTITY_ASSERTION_REQUIRED
                ),
            }
        }
    }
    Ok(AttachAuthorization {
        identity,
        refresh_sha,
        asserted,
    })
}

/// The registry entry of `existing` with a new credential minted on this
/// device recorded in it, not yet in the vault (Q85 step 3): the key file
/// is the account's (`keys/<name>/<agent>.json`, free on this device), the
/// holder record names this device (`serves` as given), and the publish
/// that follows records the credential entry with the fields set here.
pub fn attached_account(
    config: &CredentialsConfig,
    existing: &ExistingAccount,
    payload: &serde_json::Value,
    minted_by: MintedBy,
    authorization: &AttachAuthorization,
    serves: HolderServes,
) -> Account {
    // The entry first, then `now`: with no registry entry (the operator
    // removed it while the vault was locked, so no tombstone hides the
    // vault's account) `Account::new` stamps `created`, and `last_used` (set
    // to `now` below) must not precede it, or the registry fails validation
    // on its next load and every command refuses it.
    let mut account = existing
        .registry_entry
        .clone()
        .unwrap_or_else(|| Account::new(existing.name.clone(), existing.agent));
    let now = Utc::now();
    let device = this_host_device_id(config).unwrap_or_default();
    account.vault = None;
    account.holder = None;
    account.status = AccountStatus::Active;
    account.encrypted = false;
    account.last_used = now;
    account.credential_kind =
        crate::credentials::acquisition_service::recorded_login_kind(&account.agent, payload)
            .or(Some(CredentialKind::RotatingToken));
    let mut holder = HolderRecord::new(device.clone(), String::new());
    holder.since = now;
    holder.serves = Some(serves);
    holder.custody = Some(HolderCustody::Held);
    account.credentials.retain(|credential| credential.key_path.is_none());
    account.credentials.push(LocalCredential {
        id: model::new_credential_id(),
        label: String::new(),
        kind: CredentialReuse::NonReusable,
        credential_kind: account.credential_kind,
        minted_at: Some(now),
        minted_on: device,
        minted_by: Some(minted_by),
        family_sha256: authorization.refresh_sha.clone(),
        provider_account_sha256: authorization.identity.provider_account_sha256.clone(),
        holder: Some(holder),
        state: EntryState::Active,
        key_path: Some(legacy_key_path(&account)),
        in_vault: false,
        identity_asserted: authorization.asserted,
        ..LocalCredential::default()
    });
    account
}

/// Record in `account`, a registry entry of a **new** account about to be
/// saved, that this device minted its login `payload` (`minted_by`: a
/// sign-in `add` or `mint` ran, a device-code mint, an `import`), so that
/// the publish records the credential with how it was minted (Q83) rather
/// than as a login from before this design (`migration`). Only a
/// single-holder login gets one; a reusable credential is the account
/// entry's own secret.
pub fn record_minted_here(
    config: &CredentialsConfig,
    account: &mut Account,
    payload: &serde_json::Value,
    minted_by: MintedBy,
) {
    if !held::is_single_holder_login(account.agent, account.credential_kind, payload) {
        return;
    }
    let now = Utc::now();
    let device = this_host_device_id(config).unwrap_or_default();
    let refresh_sha = custody::refresh_token_sha256(account.agent, payload).unwrap_or_default();
    let identity = model::identity_of(account.agent, payload);
    let mut holder = HolderRecord::new(device.clone(), String::new());
    holder.since = now;
    holder.serves = Some(HolderServes::Device);
    holder.custody = Some(HolderCustody::Held);
    account.credentials.retain(|credential| credential.key_path.is_none());
    account.credentials.push(LocalCredential {
        id: model::new_credential_id(),
        kind: CredentialReuse::NonReusable,
        credential_kind: account.credential_kind.or(Some(CredentialKind::RotatingToken)),
        minted_at: Some(now),
        minted_on: device,
        minted_by: Some(minted_by),
        family_sha256: refresh_sha,
        provider_account_sha256: identity.provider_account_sha256,
        holder: Some(holder),
        state: EntryState::Active,
        key_path: Some(legacy_key_path(account)),
        ..LocalCredential::default()
    });
}

/// [`record_minted_here`] for the registry entry `(name, agent)` already
/// saved (an `add`, whose acquisition saves the entry itself).
pub async fn record_minted_in_registry(
    config: &CredentialsConfig,
    name: &str,
    agent: AgentSoftware,
    payload: &serde_json::Value,
    minted_by: MintedBy,
) -> Result<()> {
    let mut registry = load_registry(config).await.context("load the credential registry")?;
    if let Some(account) = registry
        .accounts
        .iter_mut()
        .find(|account| account.name == name && account.agent == agent)
    {
        record_minted_here(config, account, payload, minted_by);
        save_registry(config, &registry).await.context("save the credential registry")?;
    }
    Ok(())
}

/// Store `account` (from [`attached_account`]) and its login `payload` on
/// this device, under the credential-file lock, then record it in the vault
/// when the vault opens without a prompt (else the next unlocked push does,
/// and `list` says `not yet in the vault`). Returns the key file and
/// whether the vault recorded it.
pub async fn store_attached(
    config: &CredentialsConfig,
    account: &Account,
    payload: &serde_json::Value,
    vault_passphrase: Option<String>,
) -> Result<(std::path::PathBuf, bool)> {
    let lock = ah_credentials::storage::lock_account_credentials(config, account)
        .await
        .context("lock the credential file")?;
    let key_file = ah_credentials::storage::write_account_credentials_while_locked(
        config, account, payload, None, None,
    )
    .await
    .context("write the key file")?;
    let mut registry = load_registry(config).await.context("load the credential registry")?;
    registry
        .accounts
        .retain(|entry| !(entry.name == account.name && entry.agent == account.agent));
    registry.accounts.push(account.clone());
    save_registry(config, &registry).await.context("save the credential registry")?;
    // The name is stored again: a removal of it recorded while the vault was
    // locked must not be sealed over the attached credential. The vault still
    // lists the account exactly because that removal sealed no tombstone.
    crate::credentials::vault_bridge::drop_pending_removal(config, &account.name, &account.agent)?;
    drop(lock);
    let recorded = publish_one(config, account, vault_passphrase, None).await?;
    Ok((key_file, recorded))
}

/// Record the credentials `account` stores here in the vault, when the vault
/// opens without a prompt beyond a terminal one; the view is recomputed.
/// Returns whether anything is recorded for it. `minted_by` names how a
/// credential recorded for the first time was minted.
pub async fn publish_one(
    config: &CredentialsConfig,
    account: &Account,
    vault_passphrase: Option<String>,
    minted_by: Option<MintedBy>,
) -> Result<bool> {
    let dir = config.storage_dir().context("resolve the credentials directory")?;
    let mut vault = Vault::open(&dir);
    if !vault.is_initialized() {
        return Ok(false);
    }
    let unlocked = crate::credentials::vault_unlock::try_unlock_vault(
        &mut vault,
        vault_passphrase,
        crate::credentials::vault_unlock::PromptPolicy::IfTerminal,
    )
    .ok()
    .flatten();
    if unlocked.is_none() {
        return Ok(false);
    }
    let name = account.name.clone();
    let agent = account.agent;
    let report = publish(
        &mut vault,
        config,
        None,
        &|candidate: &Account| candidate.name == name && candidate.agent == agent,
        PublishOptions {
            relay: None,
            explicit_claims: false,
            minted_by,
        },
    )
    .await;
    let view = match &report {
        Ok(_) => refresh_view(&mut vault, config).await.map(|_| ()),
        Err(_) => Ok(()),
    };
    vault.lock();
    let report = report?;
    view?;
    {
        use std::io::Write as _;
        let mut err = std::io::stderr().lock();
        for warning in &report.warnings {
            writeln!(err, "  {warning}")?;
        }
    }
    Ok(!report.published.is_empty() || report.warnings.is_empty())
}

// ---------------------------------------------------------------------------
// Handover per credential (Q72, Q92)
// ---------------------------------------------------------------------------

/// The credential of `account` this device hands over: the one the vault
/// records as held here whose refresh token is `sha` (or this device's
/// recorded one), else the id a claim of the login gets.
pub fn handover_credential_id(
    snapshot: &VaultSnapshot,
    account: &Account,
    device: &str,
    sha: &str,
) -> String {
    let local_ids: Vec<&str> = account
        .credentials
        .iter()
        .filter(|credential| credential.key_path.is_some())
        .map(|credential| credential.id.as_str())
        .collect();
    let base = snapshot
        .account(&account.name, account.agent)
        .filter(|entry| entry.lifecycle_state() == EntryState::Active && entry.tombstone);
    if let Some(entry) = base {
        if let Some(credential) = snapshot.credentials_of(entry).into_iter().find(|credential| {
            credential.is_held_by(device)
                && (local_ids.contains(&credential.credential.id.as_str())
                    || records_hash(snapshot, credential, sha))
        }) {
            return credential.credential.id.clone();
        }
        return model::claim_credential_id(
            &account.name,
            account.agent,
            entry.account.created,
            sha,
        );
    }
    model::claim_credential_id(&account.name, account.agent, account.created, sha)
}

/// D4 of a handover (Q72, per credential Q92): the credential `credential_id`
/// of `account` moves to `target` as `handover-pending` from this device
/// (the successor marker the merge recognizes), and the account entry is
/// re-derived from it. `sha` is the refresh token handed over, `identity`
/// the login's. Returns the object ids sealed (credential entry, account
/// entry), or `None` on a store that is not a device of the vault, which
/// cannot be a holder of record (the caller writes the older release's
/// holder tombstone, which the target records as a credential when it
/// takes the login).
pub fn record_handover_pending(
    vault: &mut Vault,
    config: &CredentialsConfig,
    account: &Account,
    credential_id: &str,
    target: &str,
    sha: &str,
    identity: &AccountIdentity,
) -> Result<Option<Vec<String>>> {
    let Some(device) = ThisDevice::read(vault, config) else {
        return Ok(None);
    };
    let mut snapshot = read_snapshot(vault)?;
    let base = snapshot
        .account(&account.name, account.agent)
        .filter(|entry| entry.lifecycle_state() == EntryState::Active && entry.tombstone)
        .cloned();
    let generation = base.as_ref().map_or(account.created, |entry| entry.account.created);
    let credentials: Vec<CredentialEntry> = base
        .as_ref()
        .filter(|entry| entry.entry.is_some())
        .map(|entry| snapshot.credentials_of(entry).into_iter().cloned().collect())
        .unwrap_or_default();
    let now = Utc::now();
    let target_name = vault
        .read_devices()
        .ok()
        .and_then(|roster| roster.devices.into_iter().find(|known| known.id == target))
        .map(|known| known.name)
        .filter(|name| !name.trim().is_empty());
    let mut holder = HolderRecord::new(target, sha);
    holder.since = now;
    holder.device_name = target_name;
    holder.serves = Some(HolderServes::LlmProxy);
    holder.custody = Some(HolderCustody::HandoverPending);
    holder.handover_from = Some(device.id.clone());
    let credential = match credentials.iter().find(|known| known.credential.id == credential_id) {
        Some(recorded) => {
            let mut moved = recorded.clone();
            moved.holder = Some(holder);
            moved
        }
        None => {
            let taken: Vec<&str> =
                credentials.iter().map(|known| known.credential.label.as_str()).collect();
            CredentialEntry {
                format: ACCOUNT_CREDENTIAL_FORMAT.to_string(),
                account: CredentialAccountRef {
                    name: account.name.clone(),
                    agent: account.agent,
                    created: generation,
                },
                credential: CredentialInfo {
                    id: credential_id.to_string(),
                    label: unique_label(&device.label(), &taken),
                    kind: CredentialReuse::NonReusable,
                    credential_kind: account
                        .credential_kind
                        .or(Some(CredentialKind::RotatingToken)),
                    minted_at: now,
                    minted_on: device.id.clone(),
                    minted_by: MintedBy::Migration,
                    family_sha256: sha.to_string(),
                    provider_account_sha256: identity.provider_account_sha256.clone(),
                },
                holder: Some(holder),
                secret: None,
                secret_in: None,
                entry: CredentialEntryMeta {
                    revision: 0,
                    state: EntryState::Active,
                    retired_at: None,
                    updated_at: now,
                    updated_by: device.id.clone(),
                },
            }
        }
    };
    let credential_object = credential.object_id();
    write_credential(vault, &mut snapshot, &device, credential.clone())?;
    let mut all: Vec<CredentialEntry> = credentials
        .into_iter()
        .filter(|known| known.credential.id != credential_id)
        .collect();
    all.push(
        snapshot
            .credentials
            .iter()
            .find(|known| known.object_id() == credential_object)
            .cloned()
            .unwrap_or(credential),
    );
    let recorded_identity = base
        .as_ref()
        .and_then(|entry| entry.entry.as_ref())
        .and_then(|meta| meta.identity.clone());
    let identity = if identity.source == IdentitySource::Claims {
        model::merge_identity(recorded_identity.as_ref(), Some(identity))
    } else {
        recorded_identity.or_else(|| Some(identity.clone()))
    };
    let shape = base.as_ref().map_or_else(|| account.clone(), RegistryVaultPayload::to_account);
    let base_now = snapshot.account(&account.name, account.agent).cloned();
    write_account_entry(
        vault,
        &mut snapshot,
        &device,
        &shape,
        base_now.as_ref(),
        &all,
        identity.as_ref(),
    )?;
    Ok(Some(vec![
        credential_object,
        vault_bridge::registry_object_id(&account.name, &account.agent),
    ]))
}

/// What the target finds in the vault about a handover of `sha` from
/// `from` of the account `(name, agent)` (Q72, T1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandoverRecord {
    /// The credential entry the handing device wrote, pending to this
    /// device: its id.
    Pending(String),
    /// No entry of this model names it: the handing device runs an older
    /// release (its account entry is an older release's holder tombstone, or
    /// none), so the login is recorded as a claim once taken.
    Legacy,
    /// The account has an entry of this model but no credential pending to
    /// this device for this login has reached it yet: the handover is
    /// taken at a later pull (an entry without its handover object is not
    /// acted on, and neither is a handover object without its entry).
    NotYet,
}

/// The vault's record of the handover the target `device` is about to take
/// (see [`HandoverRecord`]).
pub fn handover_record(
    vault: &mut Vault,
    name: &str,
    agent: AgentSoftware,
    device: &str,
    sha: &str,
) -> Result<HandoverRecord> {
    let snapshot = read_snapshot(vault)?;
    let pending = snapshot.credentials.iter().find(|credential| {
        credential.account.name == name
            && credential.account.agent == agent
            && credential.holder.as_ref().is_some_and(|holder| {
                holder.device == device && holder.handed_over_refresh_token_sha256 == sha
            })
    });
    if let Some(pending) = pending {
        return Ok(HandoverRecord::Pending(pending.credential.id.clone()));
    }
    match snapshot.account(name, agent) {
        Some(entry) if entry.entry.is_some() && entry.lifecycle_state() == EntryState::Active => {
            Ok(HandoverRecord::NotYet)
        }
        _ => Ok(HandoverRecord::Legacy),
    }
}

// ---------------------------------------------------------------------------
// Launches of metadata entries (Q68)
// ---------------------------------------------------------------------------

/// The refusal of a local launch of `account` when this device holds none
/// of its secrets: `credential_held_elsewhere` naming the holders, or
/// `credential_held_by_llm_proxy` when the proxy serves it (Q25, Q68).
/// `None` for an account with a secret here.
pub fn metadata_launch_refusal(account: &Account) -> Option<String> {
    if !account.is_metadata_entry() {
        return None;
    }
    let holders: Vec<String> = account
        .credentials
        .iter()
        .filter(|credential| credential.state == EntryState::Active)
        .filter_map(|credential| credential.holder.as_ref())
        .map(|holder| {
            let name = holder.device_name.clone().unwrap_or_else(|| holder.device.clone());
            match holder.serves_or_default() {
                HolderServes::LlmProxy => format!("{name} (served by the LLM proxy)"),
                HolderServes::Device => name,
            }
        })
        .collect();
    let served = account.credentials.iter().any(|credential| {
        credential.state == EntryState::Active
            && credential
                .holder
                .as_ref()
                .is_some_and(|holder| holder.serves_or_default() == HolderServes::LlmProxy)
    });
    let code = if served && holders.len() == 1 {
        crate::credentials::custody::CREDENTIAL_HELD_BY_LLM_PROXY
    } else {
        model::CREDENTIAL_HELD_ELSEWHERE
    };
    Some(if holders.is_empty() {
        format!(
            "{code}: account '{}' is listed from the vault, but no credential of it is on this \
             device",
            account.name
        )
    } else {
        format!(
            "{code}: account '{}' is held by {}; no credential of it is on this device, so a \
             local launch cannot use it (launch through the LLM proxy, or mint a credential of \
             the account on this device: {})",
            account.name,
            holders.join(", "),
            ah_credentials::vault_account::on_demand::mint_commands(account)
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_credentials::vault_account::{AccountEntryMeta, IdentitySource};

    fn held_entry(revision: Option<u64>, holder_device: &str) -> RegistryVaultPayload {
        let mut account = Account::new("work-a".into(), AgentSoftware::Codex);
        account.created = "2026-10-20T08:00:00Z".parse().unwrap();
        let mut holder = HolderRecord::new(holder_device, "ab".repeat(32));
        holder.since = "2026-10-20T09:00:00Z".parse().unwrap();
        let mut payload = RegistryVaultPayload::tombstone(&account, holder);
        payload.entry = revision.map(|revision| {
            let mut meta = AccountEntryMeta::first(
                "dev-custodian",
                AccountIdentity {
                    provider_account_sha256: "11".repeat(32),
                    source: IdentitySource::Claims,
                    limit_provider: "openai-chatgpt".into(),
                },
                "2026-10-20T09:00:00Z".parse().unwrap(),
            );
            meta.revision = revision;
            meta
        });
        payload
    }

    fn bytes(payload: &RegistryVaultPayload) -> Vec<u8> {
        payload.to_bytes().unwrap()
    }

    /// A relay that serves an older version of an entry cannot roll it
    /// back: the pull refuses a lower sealed revision.
    #[test]
    #[serial_test::parallel(env)]
    fn a_replayed_older_entry_is_refused_on_pull() {
        let merger = EntryMerger::new("dev-b");
        let id = "acct_work-a_codex";
        assert!(merger.handles(id));
        assert!(merger.handles("cred_work-a_codex_c-0123456789ab"));
        assert!(merger.handles("credstatus_work-a_codex_c-0123456789ab"));
        assert!(!merger.handles("svc_figma_pat"));
        let newer = bytes(&held_entry(Some(7), "dev-custodian"));
        let older = bytes(&held_entry(Some(6), "dev-custodian"));
        assert_eq!(
            merger.on_pull(id, Some(&newer), &older),
            PullDecision::Refuse
        );
        assert_eq!(
            merger.on_pull(id, Some(&older), &newer),
            PullDecision::Install
        );
        assert_eq!(merger.on_pull(id, None, &older), PullDecision::Install);
    }

    /// An older release's write over an entry of this model is installed
    /// and merged, keeping the revision and identity, and the merge is
    /// sealed for the next push.
    #[test]
    #[serial_test::parallel(env)]
    fn an_older_release_write_is_merged_on_pull() {
        let merger = EntryMerger::new("dev-b");
        let id = "acct_work-a_codex";
        let recorded = bytes(&held_entry(Some(4), "dev-custodian"));
        let old_write = bytes(&held_entry(None, "dev-new-holder"));
        match merger.on_pull(id, Some(&recorded), &old_write) {
            PullDecision::InstallThenSeal(merged) => {
                let merged = RegistryVaultPayload::parse(&merged).unwrap();
                let meta = merged.entry.unwrap();
                assert_eq!(meta.revision, 5);
                assert_eq!(meta.identity.unwrap().source, IdentitySource::Claims);
                assert_eq!(merged.holder.unwrap().device, "dev-new-holder");
            }
            other => panic!("expected a merge, got {other:?}"),
        }
    }

    /// A push conflict merges: an equivalent remote is taken as it is, a
    /// concurrent change is merged and pushed; two older-release writes keep
    /// the freshness rule.
    #[test]
    #[serial_test::parallel(env)]
    fn push_conflicts_merge_or_take_the_remote() {
        let merger = EntryMerger::new("dev-a");
        let id = "acct_work-a_codex";
        let remote = held_entry(Some(3), "dev-custodian");
        let mut same = remote.clone();
        same.entry.as_mut().unwrap().revision = 4;
        assert_eq!(
            merger.on_conflict(id, &bytes(&same), &bytes(&remote)),
            ConflictDecision::TakeRemote
        );
        let mut aliased = remote.clone();
        aliased.account.aliases = vec!["team".into()];
        aliased.entry.as_mut().unwrap().descriptive_updated_at = Some(Utc::now());
        aliased.entry.as_mut().unwrap().revision = 4;
        match merger.on_conflict(id, &bytes(&aliased), &bytes(&remote)) {
            ConflictDecision::Push(merged) => {
                let merged = RegistryVaultPayload::parse(&merged).unwrap();
                assert_eq!(merged.account.aliases, vec!["team".to_string()]);
                assert_eq!(merged.entry.unwrap().revision, 5);
            }
            other => panic!("expected a merged push, got {other:?}"),
        }
        assert_eq!(
            merger.on_conflict(
                id,
                &bytes(&held_entry(None, "a")),
                &bytes(&held_entry(None, "b"))
            ),
            ConflictDecision::Default
        );
    }

    /// Q69: a claim refused with `409` against another device's claim of the
    /// same family takes the relay's version, even when this device's clock
    /// stamped an earlier `since` (Q71's custody rule would hand it over).
    #[test]
    #[serial_test::parallel(env)]
    fn a_first_claim_refused_by_the_relay_takes_the_relays_claim() {
        let claim = |device: &str, since: &str| {
            let since: chrono::DateTime<Utc> = since.parse().unwrap();
            let mut holder = HolderRecord::new(device, String::new());
            holder.since = since;
            holder.custody = Some(HolderCustody::Held);
            CredentialEntry {
                format: ACCOUNT_CREDENTIAL_FORMAT.to_string(),
                account: CredentialAccountRef {
                    name: "work-a".into(),
                    agent: AgentSoftware::Codex,
                    created: "2026-10-20T08:00:00Z".parse().unwrap(),
                },
                credential: CredentialInfo {
                    id: "c-0123456789ab".into(),
                    label: device.into(),
                    kind: CredentialReuse::NonReusable,
                    credential_kind: Some(CredentialKind::RotatingToken),
                    minted_at: since,
                    minted_on: device.into(),
                    minted_by: MintedBy::Migration,
                    family_sha256: "dd".repeat(32),
                    provider_account_sha256: String::new(),
                },
                holder: Some(holder),
                secret: None,
                secret_in: None,
                entry: CredentialEntryMeta {
                    revision: 1,
                    state: EntryState::Active,
                    retired_at: None,
                    updated_at: since,
                    updated_by: device.into(),
                },
            }
        };
        let on_relay = claim("dev-a", "2026-10-20T10:05:00Z");
        let mine = claim("dev-b", "2026-10-20T10:00:00Z");
        let id = mine.object_id();
        let merger = EntryMerger::new("dev-b");
        assert_eq!(
            merger.on_conflict(
                &id,
                &mine.to_bytes().unwrap(),
                &on_relay.to_bytes().unwrap()
            ),
            ConflictDecision::TakeRemote
        );
    }

    /// `push --account` uploads the account's credential entries and status
    /// objects with it.
    #[test]
    #[serial_test::parallel(env)]
    fn account_selection_uploads_the_credential_objects_of_the_account() {
        let ids: std::collections::BTreeSet<String> =
            ["acct_work-a_codex".to_string()].into_iter().collect();
        let selects =
            |id: &str| crate::credentials::adoption::AccountSelection::selects_object(&ids, id);
        assert!(selects("cred_work-a_codex_c-0123456789ab"));
        assert!(selects("credstatus_work-a_codex_c-0123456789ab"));
        assert!(!selects("cred_work-b_codex_c-0123456789ab"));
        assert!(!selects("cred_work-a_codex_not-an-id"));
    }

    /// A metadata entry is refused for a local launch, naming its holders.
    #[test]
    #[serial_test::parallel(env)]
    fn a_metadata_entry_is_refused_naming_its_holders() {
        let mut account = Account::new("work-a".into(), AgentSoftware::Codex);
        assert_eq!(
            metadata_launch_refusal(&account),
            None,
            "an ordinary account"
        );
        let mut holder = HolderRecord::new("dev-laptop", "");
        holder.device_name = Some("laptop-a".into());
        holder.serves = Some(HolderServes::Device);
        account.credentials = vec![LocalCredential {
            id: "c-0123456789ab".into(),
            holder: Some(holder),
            ..LocalCredential::default()
        }];
        account.vault = Some(ah_credentials::vault_account::AccountVaultView {
            state: EntryState::Active,
            retired_at: None,
            identity: None,
            revision: 3,
            in_vault: true,
            metadata_only: true,
            unclaimed: false,
            identity_shared_with: Vec::new(),
            merged_into: None,
        });
        let refusal = metadata_launch_refusal(&account).expect("refused");
        assert!(
            refusal.starts_with("credential_held_elsewhere"),
            "{refusal}"
        );
        assert!(refusal.contains("laptop-a"), "{refusal}");
        let error = crate::agent::account_resolution::refuse_held_account(&account).unwrap_err();
        assert!(error.to_string().contains("credential_held_elsewhere"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn labels_are_unique_within_an_account() {
        assert_eq!(unique_label("laptop", &[]), "laptop");
        assert_eq!(unique_label("laptop", &["laptop"]), "laptop-2");
        assert_eq!(unique_label("laptop", &["laptop", "laptop-2"]), "laptop-3");
    }

    /// Regression (VAR-AREQ1): another device's independent creation of the
    /// name, pulled, is merged into one generation (the earlier creation's)
    /// and uploaded, never installed over this device's own.
    #[test]
    #[serial_test::parallel(env)]
    fn a_pulled_concurrent_creation_is_merged_into_the_earlier_one() {
        let merger = EntryMerger::new("dev-a");
        let id = "acct_work-a_codex";
        let mine = held_entry(Some(1), "dev-a");
        let mut theirs = held_entry(Some(1), "dev-b");
        theirs.account.created = mine.account.created + chrono::Duration::minutes(5);
        for (local, remote) in [(&mine, &theirs), (&theirs, &mine)] {
            match merger.on_pull(id, Some(&bytes(local)), &bytes(remote)) {
                PullDecision::InstallThenSeal(merged) => {
                    let merged = RegistryVaultPayload::parse(&merged).unwrap();
                    assert_eq!(merged.account.created, mine.account.created);
                    assert_eq!(merged.entry.unwrap().revision, 2);
                }
                other => panic!("expected a merge, got {other:?}"),
            }
        }
        // One creation: installed as it is.
        let mut later = mine.clone();
        later.entry.as_mut().unwrap().revision = 2;
        assert_eq!(
            merger.on_pull(id, Some(&bytes(&mine)), &bytes(&later)),
            PullDecision::Install
        );
    }

    /// Regression (secret safety): an older release's sealed copy of the
    /// rotating login, pulled over this device's held entry, is installed
    /// (it is what the relay serves) and immediately sealed over with the
    /// held entry, which carries no secret.
    #[test]
    #[serial_test::parallel(env)]
    fn a_pulled_older_release_copy_is_sealed_over_with_the_held_entry() {
        let merger = EntryMerger::new("dev-b");
        let id = "acct_work-a_codex";
        let recorded = held_entry(Some(4), "dev-custodian");
        let mut account = Account::new("work-a".into(), AgentSoftware::Codex);
        account.created = recorded.account.created;
        account.credential_kind = Some(CredentialKind::RotatingToken);
        let copy = RegistryVaultPayload::from_account(
            &account,
            serde_json::json!({"tokens": {"refresh_token": "fake-refresh-old-copy"}}),
            None,
        );
        match merger.on_pull(id, Some(&bytes(&recorded)), &bytes(&copy)) {
            PullDecision::InstallThenSeal(merged) => {
                assert!(!String::from_utf8_lossy(&merged).contains("fake-refresh-old-copy"));
                let merged = RegistryVaultPayload::parse(&merged).unwrap();
                assert!(merged.tombstone && merged.credential.is_null());
                assert_eq!(merged.holder.unwrap().device, "dev-custodian");
                assert_eq!(merged.entry.unwrap().revision, 5);
            }
            other => panic!("expected the held entry sealed over the copy, got {other:?}"),
        }
        // And on a push conflict against it, the held entry is pushed.
        match merger.on_conflict(id, &bytes(&recorded), &bytes(&copy)) {
            ConflictDecision::Push(merged) => {
                assert!(!String::from_utf8_lossy(&merged).contains("fake-refresh-old-copy"));
            }
            other => panic!("expected the held entry pushed, got {other:?}"),
        }
    }

    /// The pull rule for an unknown identity: a login is retired only when
    /// the ledger records a sealed copy it may have come from; otherwise it
    /// is kept and reported.
    #[test]
    #[serial_test::parallel(env)]
    fn an_unknown_identity_retires_only_a_login_the_ledger_traces_to_a_copy() {
        let mut warnings = Vec::new();
        assert_eq!(
            unknown_identity_decision("claude:desk", None, &mut warnings),
            None
        );
        assert!(warnings[0].contains(model::IDENTITY_ASSERTION_REQUIRED));
        // An earlier entry of this model, or a holder tombstone, is no copy.
        let held = held_entry(Some(2), "dev-a");
        let mut warnings = Vec::new();
        assert_eq!(
            unknown_identity_decision("claude:desk", Some(&held), &mut warnings),
            None
        );
        // An older release's sealed copy is.
        let mut account = Account::new("desk".into(), AgentSoftware::Claude);
        account.credential_kind = Some(CredentialKind::RotatingToken);
        let copy = RegistryVaultPayload::from_account(
            &account,
            serde_json::json!({"claudeAiOauth": {"refreshToken": "fake-refresh"}}),
            None,
        );
        let mut warnings = Vec::new();
        assert!(unknown_identity_decision("claude:desk", Some(&copy), &mut warnings).is_some());
        assert!(warnings.is_empty());
    }
}
