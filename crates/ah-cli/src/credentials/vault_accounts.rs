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
    self as model, ACCOUNT_CREDENTIAL_FORMAT, AccountEntryMeta, AccountIdentity,
    CREDENTIAL_STATUS_FORMAT, CredentialAccountRef, CredentialEntry, CredentialEntryMeta,
    CredentialInfo, CredentialReuse, CredentialStatus, EntryState, HolderCustody, HolderServes,
    HolderStateReport, IdentitySource, LocalCredential, MergeStamp, MintedBy,
    SECRET_IN_ACCOUNT_ENTRY, StatusAccountRef, VaultSnapshot,
};
use ah_credentials::{
    Account, AccountStatus, AgentSoftware, CredentialKind, CredentialsConfig, HolderRecord,
    RegistryVaultPayload,
};
use ah_vault::{LocalObject, Vault};
use ah_vault_sync_client::{ConflictDecision, ObjectMerger, PullDecision};
use anyhow::{Context, Result};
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
    let snapshot = read_snapshot(vault)?;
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

/// Publish the entries of every credential this device holds, for the
/// registry accounts `select` accepts (`push --account`). `vault` must be
/// unlocked; `passphrase` reads an entry encrypted at rest. Nothing is
/// uploaded here: the push that follows uploads what was sealed.
pub async fn publish(
    vault: &mut Vault,
    config: &CredentialsConfig,
    passphrase: Option<&str>,
    select: &(dyn Fn(&Account) -> bool + Sync),
    relay: Option<&ah_vault_sync_client::VaultSyncClient>,
) -> Result<BridgeReport> {
    let mut report = BridgeReport::default();
    let Some(device) = ThisDevice::read(vault, config) else {
        // A store that is not a vault device cannot be a holder: it has no
        // device id to name.
        return Ok(report);
    };
    let mut snapshot = read_snapshot(vault)?;
    if let Some(client) = relay {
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
            continue;
        }
        let Ok(payload) = read_account_credentials(config, &account, passphrase).await else {
            continue;
        };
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
                if !entry
                    .credentials
                    .iter()
                    .any(|credential| credential.id == id && credential.key_path.is_some())
                {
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
        }
    }
    if changed_registry {
        save_registry(config, &registry).await.context("save the credential registry")?;
    }
    Ok(report)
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
}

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
    let existing = snapshot.account(&account.name, account.agent).cloned();

    // Which account entry this login is recorded under.
    let base: Option<RegistryVaultPayload> = match &existing {
        None => None,
        Some(entry) if entry.is_deletion() => {
            let deleted_at = entry.deleted_at.unwrap_or(entry.account.created);
            if entry.lifecycle_state() == EntryState::Retired {
                return Ok(Published::Withheld(
                    "the account is retired in the vault; a new login under its name starts a \
                     new generation"
                        .into(),
                ));
            }
            if account.created <= deleted_at {
                return Ok(Published::Withheld(
                    "removed on another device (`ah credentials pull` retires this copy)".into(),
                ));
            }
            // The name was added again here after the removal: a new
            // generation, continuing the removal's revision.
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
            // (Q76); any other stays unclaimed until the operator claims it.
            if !held_here {
                return Ok(Published::Withheld(
                    "unclaimed: the vault holds a copy sealed by an older release and no holder \
                     is recorded"
                        .into(),
                ));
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
    let fresh = base.as_ref().is_some_and(|entry| entry.is_deletion() || !entry.tombstone);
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
    let mine = credentials.iter().find(|credential| {
        credential.is_held_by(&device.id)
            && (local_ids.contains(credential.credential.id.as_str())
                || (!refresh_sha.is_empty() && credential.credential.family_sha256 == refresh_sha)
                || local_ids.is_empty())
    });

    if mine.is_none() {
        if let Some(entry) = base.as_ref().filter(|entry| entry.entry.is_some() && !fresh) {
            let recorded = entry.entry.as_ref().and_then(|meta| meta.identity.clone());
            let others_hold = credentials.iter().any(|credential| {
                credential.entry.state == EntryState::Active && !credential.is_held_by(&device.id)
            });
            if let Some(recorded) = &recorded {
                if identity.conflicts_with(recorded) {
                    return Ok(Published::Withheld(format!(
                        "{}: the vault's account of this name belongs to another provider \
                         account; add this login under another name",
                        model::ACCOUNT_NAME_TAKEN
                    )));
                }
            }
            let same = recorded
                .as_ref()
                .is_some_and(|recorded| identity.same_claimed_account(recorded));
            if others_hold && !same {
                return Ok(Published::Withheld(format!(
                    "{}: the account's identity, or this login's, is not known, so attaching \
                     it to the account needs the operator's assertion",
                    model::IDENTITY_ASSERTION_REQUIRED
                )));
            }
            if !refresh_sha.is_empty()
                && snapshot
                    .recorded_refresh_token_hashes(&account.name, account.agent)
                    .contains(&refresh_sha)
            {
                return Ok(Published::Withheld(format!(
                    "{}: its refresh token is one the account records for another credential (a \
                     copy, never a credential of its own)",
                    model::REFRESH_TOKEN_SHARED
                )));
            }
        }
    }

    let now = Utc::now();
    let serves =
        if held_here {
            account.holder.as_ref().and_then(|holder| holder.serves).unwrap_or(
                if device.custodian {
                    HolderServes::LlmProxy
                } else {
                    HolderServes::Device
                },
            )
        } else {
            HolderServes::Device
        };
    let mut holder = match (
        held_here,
        mine.and_then(|credential| credential.holder.clone()),
    ) {
        (true, _) => account.holder.clone().expect("held here").custody_only(),
        (false, Some(recorded)) => recorded.custody_only(),
        (false, None) => {
            let mut holder = HolderRecord::new(device.id.clone(), String::new());
            holder.since = account.created.min(now);
            holder
        }
    };
    holder.device_name = device.name.clone();
    holder.serves = Some(serves);
    holder.custody = Some(HolderCustody::Held);

    let credential = match mine {
        Some(recorded) => {
            let mut updated = recorded.clone();
            updated.holder = Some(holder.clone());
            updated
        }
        None => {
            let taken: Vec<&str> =
                credentials.iter().map(|c| c.credential.label.as_str()).collect();
            CredentialEntry {
                format: ACCOUNT_CREDENTIAL_FORMAT.to_string(),
                account: CredentialAccountRef {
                    name: account.name.clone(),
                    agent: account.agent,
                    created: generation,
                },
                credential: CredentialInfo {
                    id: model::new_credential_id(),
                    label: unique_label(&device.label(), &taken),
                    kind: CredentialReuse::NonReusable,
                    credential_kind: account
                        .credential_kind
                        .or(Some(CredentialKind::RotatingToken)),
                    minted_at: holder.since,
                    minted_on: device.id.clone(),
                    // A login stored before this design is recorded without
                    // a sign-in (Q91).
                    minted_by: MintedBy::Migration,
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
    wrote |= write_status(
        vault,
        snapshot,
        device,
        account,
        payload,
        &credential,
        &refresh_sha,
    )?;

    // The account entry, with its derived fields recomputed.
    let mut all: Vec<CredentialEntry> =
        credentials.into_iter().filter(|entry| entry.credential.id != id).collect();
    all.push(credential);
    wrote |= write_account_entry(
        vault,
        snapshot,
        device,
        account,
        base.as_ref(),
        &all,
        &identity,
        None,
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
    wrote |= write_account_entry(
        vault,
        snapshot,
        device,
        account,
        Some(&entry),
        &all,
        &identity,
        Some(&id),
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
/// device) writes it.
fn write_status(
    vault: &mut Vault,
    snapshot: &mut VaultSnapshot,
    device: &ThisDevice,
    account: &Account,
    payload: &serde_json::Value,
    credential: &CredentialEntry,
    refresh_sha: &str,
) -> Result<bool> {
    let Some(holder) = credential.holder.as_ref() else {
        return Ok(false);
    };
    let held_here = held::is_held_by(account, Some(&device.id));
    let (state, reason) = holder_state_of(account, held_here);
    let id = model::credential_status_id(&account.name, account.agent, &credential.credential.id);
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
            name: account.name.clone(),
            agent: account.agent,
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
            access_expires_at: held::access_expires_at(account.agent, payload),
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

/// Write the account entry of `account` with its derived fields recomputed
/// from `credentials`: the compatibility holder (the holder-tombstone shape)
/// when there is no primary reusable credential, else the sealed envelope
/// `base` already is, gaining its `entry`. Identity is set once (Q82 rule 4).
#[allow(clippy::too_many_arguments)]
fn write_account_entry(
    vault: &mut Vault,
    snapshot: &mut VaultSnapshot,
    device: &ThisDevice,
    account: &Account,
    base: Option<&RegistryVaultPayload>,
    credentials: &[CredentialEntry],
    identity: &AccountIdentity,
    primary: Option<&str>,
) -> Result<bool> {
    let now = Utc::now();
    let live_base = base.filter(|entry| !entry.is_deletion());
    let recorded_identity = live_base
        .and_then(|entry| entry.entry.as_ref())
        .and_then(|meta| meta.identity.clone());
    let identity = if identity.source == IdentitySource::Claims {
        model::merge_identity(recorded_identity.as_ref(), Some(identity))
    } else {
        recorded_identity.or_else(|| Some(identity.clone()))
    };
    let mut next = match (primary, live_base) {
        (Some(_), Some(entry)) => entry.clone(),
        _ => {
            let Some(holder) = model::compatibility_holder(credentials) else {
                return Ok(false);
            };
            let mut shape_of = account.clone();
            if let Some(entry) = live_base {
                // Keep what the vault records of the account itself.
                shape_of.aliases = entry.account.aliases.clone();
                shape_of.created = entry.account.created;
                shape_of.credential_kind =
                    entry.account.credential_kind.or(account.credential_kind);
            }
            RegistryVaultPayload::tombstone(&shape_of, holder)
        }
    };
    let recorded_meta = base.and_then(|entry| entry.entry.clone());
    let mut meta = match recorded_meta.clone().filter(|_| live_base.is_some()) {
        Some(meta) => meta,
        None => AccountEntryMeta::first(
            &device.id,
            identity.clone().unwrap_or_else(|| AccountIdentity::unknown("")),
            now,
        ),
    };
    meta.identity = identity;
    meta.primary_credential = primary.map(str::to_string);
    meta.state = EntryState::Active;
    meta.retired_at = None;
    next.entry = Some(meta);
    if let Some(entry) = live_base {
        if model::same_account_entry(entry, &next) {
            return Ok(false);
        }
    }
    let revision = base.and_then(model::account_revision).unwrap_or(0) + 1;
    if let Some(meta) = next.entry.as_mut() {
        meta.revision = revision;
        meta.updated_at = now;
        meta.updated_by = device.id.clone();
    }
    let id = vault_bridge::registry_object_id(&account.name, &account.agent);
    seal(vault, &id, &next.to_bytes()?)?;
    snapshot.accounts.retain(|entry| {
        !(entry.account.name == account.name && entry.account.agent == account.agent)
    });
    snapshot.accounts.push(next);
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
             local launch cannot use it (launch through the LLM proxy, or sign in to the \
             account on this device)",
            account.name,
            holders.join(", ")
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
