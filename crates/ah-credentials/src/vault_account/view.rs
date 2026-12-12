// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The local registry as a **view of the vault** (decision Q67;
//! `specs/Vault-Account-Credentials.md` § Local registry) and what `ah
//! credentials list` and `status` show of it (decision Q90).
//!
//! A device's `accounts.toml` keeps one entry per account, as before. Each
//! entry gains:
//!
//! - `[[accounts.credentials]]`, one [`LocalCredential`] per credential
//!   minted in the account, from the vault's credential entries and, for a
//!   credential whose secret is on this device, its `key_path`;
//! - `[accounts.vault]`, an [`AccountVaultView`]: the account entry's state,
//!   identity, revision, and whether the entry is a **metadata entry** (an
//!   account whose secrets are all on other devices: no key file here, never
//!   launched; decision Q68).
//!
//! [`project`] computes that view from a [`VaultSnapshot`] (the account,
//! credential and status objects this device's vault holds) and the
//! registry. It is pure: the caller reads the vault and saves the registry.
//! It never touches a key file, a holder record of a login this device
//! holds, or anything a launch reads from an account that has a secret here.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::entry::{
    CredentialEntry, CredentialReuse, CredentialStatus, EntryState, HolderServes, MintedBy,
    SECRET_IN_ACCOUNT_ENTRY,
};
use super::identity::{AccountIdentity, IdentitySource};
use crate::kind::CredentialKind;
use crate::types::{Account, AccountRegistry, AccountStatus, AgentSoftware, HolderRecord};
use crate::vault_payload::RegistryVaultPayload;

/// One credential of an account as this device knows it (a
/// `[[accounts.credentials]]` table).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct LocalCredential {
    /// The credential id (`c-…`), empty for a credential known only from an
    /// older release's holder tombstone.
    #[serde(default)]
    pub id: String,
    /// Unique within the account.
    #[serde(default)]
    pub label: String,
    pub kind: CredentialReuse,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_kind: Option<CredentialKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub minted_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub minted_on: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minted_by: Option<MintedBy>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub family_sha256: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub provider_account_sha256: String,
    /// The holder record (custody fields) of a non-reusable credential.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holder: Option<HolderRecord>,
    pub state: EntryState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub retired_at: Option<DateTime<Utc>>,
    /// Where the secret is on this device, relative to the credentials
    /// directory (`keys/<name>/<agent>.json` for a login stored before this
    /// design). `None` when the secret is not here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_path: Option<String>,
    /// Whether this is the account's primary reusable credential (its secret
    /// is the account entry's).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub primary: bool,
    /// The holder's last report (Q87), when one matches the holder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holder_state: Option<HolderStateView>,
    /// The plan the holder last observed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    /// Whether the vault has its entry (`false`: not yet in the vault).
    #[serde(default)]
    pub in_vault: bool,
    /// The entry's revision this view was built from.
    #[serde(default)]
    pub revision: u64,
    /// Recorded under a concurrent creation of the account's name (a device
    /// created the name before it saw the vault's entry; see
    /// [`VaultSnapshot::credentials_of`]): listed under the account, flagged,
    /// never dropped (VAR-AREQ1).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub concurrent_creation: bool,
    /// The operator asserted, when this device attached the credential to
    /// the account, that it is the account's (Q82 rule 3: a terminal
    /// confirmation or `--same-account`); the publish records the account's
    /// identity as `asserted`. Only set on a credential not yet in the vault.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub identity_asserted: bool,
}

impl Default for LocalCredential {
    fn default() -> Self {
        Self {
            id: String::new(),
            label: String::new(),
            kind: CredentialReuse::NonReusable,
            credential_kind: None,
            minted_at: None,
            minted_on: String::new(),
            minted_by: None,
            family_sha256: String::new(),
            provider_account_sha256: String::new(),
            holder: None,
            state: EntryState::Active,
            retired_at: None,
            key_path: None,
            primary: false,
            holder_state: None,
            plan: None,
            in_vault: false,
            revision: 0,
            concurrent_creation: false,
            identity_asserted: false,
        }
    }
}

impl LocalCredential {
    /// Whether this device has the secret.
    pub fn secret_here(&self) -> bool {
        self.key_path.is_some()
    }

    /// Whether `device` holds it.
    pub fn is_held_by(&self, device: Option<&str>) -> bool {
        matches!((&self.holder, device), (Some(holder), Some(device)) if holder.device == device)
    }

    /// The view of a vault credential entry, with the account's lifecycle
    /// dominating its own (Q88) and the holder's status when one matches.
    pub fn from_entry(
        entry: &CredentialEntry,
        account_state: EntryState,
        status: Option<&CredentialStatus>,
    ) -> Self {
        let state = entry.entry.state.max(account_state);
        Self {
            id: entry.credential.id.clone(),
            label: entry.credential.label.clone(),
            kind: entry.credential.kind,
            credential_kind: entry.credential.credential_kind,
            minted_at: Some(entry.credential.minted_at),
            minted_on: entry.credential.minted_on.clone(),
            minted_by: Some(entry.credential.minted_by),
            family_sha256: entry.credential.family_sha256.clone(),
            provider_account_sha256: entry.credential.provider_account_sha256.clone(),
            holder: entry.holder.as_ref().map(HolderRecord::custody_only),
            state,
            retired_at: entry.entry.retired_at,
            key_path: None,
            primary: entry.secret_in.as_deref() == Some(SECRET_IN_ACCOUNT_ENTRY),
            holder_state: status.map(HolderStateView::of),
            plan: status.and_then(|status| status.plan.clone()),
            in_vault: true,
            revision: entry.entry.revision,
            concurrent_creation: false,
            identity_asserted: false,
        }
    }
}

/// The holder's last report of a credential (from its status object).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HolderStateView {
    pub state: String,
    #[schemars(with = "String")]
    pub since: DateTime<Utc>,
    #[schemars(with = "String")]
    pub reported_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reason: String,
}

impl HolderStateView {
    fn of(status: &CredentialStatus) -> Self {
        Self {
            state: status.holder_state.state.clone(),
            since: status.holder_state.since,
            reported_at: status.reported_at,
            reason: status.holder_state.reason.clone(),
        }
    }
}

/// What the vault says about an account (the `[accounts.vault]` table).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AccountVaultView {
    /// The account entry's lifecycle state.
    pub state: EntryState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub retired_at: Option<DateTime<Utc>>,
    /// The account's identity (Q82).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<AccountIdentity>,
    /// The account entry's revision (0: an older release's entry).
    #[serde(default)]
    pub revision: u64,
    /// Whether the vault has an entry for the account.
    #[serde(default)]
    pub in_vault: bool,
    /// A **metadata entry**: every secret of the account is on other
    /// devices; this entry has no key file and is never launched.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub metadata_only: bool,
    /// The vault holds a copy of a single-holder login sealed by an older
    /// release, and no holder is recorded (Q78): `unclaimed`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unclaimed: bool,
    /// The other active accounts of the agent found to share this account's
    /// identity (Q82 rule 5; reported, never merged automatically).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub identity_shared_with: Vec<String>,
    /// The account this one was merged into.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merged_into: Option<String>,
}

/// The objects of the two-level model this device's vault holds, opened.
#[derive(Debug, Clone, Default)]
pub struct VaultSnapshot {
    /// Every account entry (`acct/…`), old format included.
    pub accounts: Vec<RegistryVaultPayload>,
    /// Every credential entry (`cred/…`).
    pub credentials: Vec<CredentialEntry>,
    /// Every credential status object (`credstatus/…`).
    pub statuses: Vec<CredentialStatus>,
}

impl VaultSnapshot {
    /// The account entry of `(name, agent)`.
    pub fn account(&self, name: &str, agent: AgentSoftware) -> Option<&RegistryVaultPayload> {
        self.accounts
            .iter()
            .find(|payload| payload.account.name == name && payload.account.agent == agent)
    }

    /// The credential entries of `entry`'s account and generation, and of a
    /// concurrent creation of it: a credential whose account `created` is
    /// later than the entry's, recorded by a device that created the name
    /// before it saw this entry ([`super::merge::merge_account_entries`]
    /// keeps the earlier creation, so the later one's credentials would
    /// otherwise stop being listed). A credential of an earlier generation
    /// (one removed before the name was added again) is never listed under
    /// it.
    pub fn credentials_of(&self, entry: &RegistryVaultPayload) -> Vec<&CredentialEntry> {
        let mut credentials: Vec<&CredentialEntry> = self
            .credentials
            .iter()
            .filter(|credential| {
                credential.account.name == entry.account.name
                    && credential.account.agent == entry.account.agent
                    && (credential.account.created == entry.account.created
                        || (credential.account.created > entry.account.created
                            && !entry.is_deletion()))
            })
            .collect();
        credentials.sort_by(|a, b| {
            (a.credential.minted_at, &a.credential.id)
                .cmp(&(b.credential.minted_at, &b.credential.id))
        });
        credentials
    }

    /// The record `credential` lives under now: itself, or, when its account
    /// was merged into another (Q82 rule 5), the credential of the same id
    /// the merge re-recorded under that account. A merge moves credentials,
    /// it never removes them, so the absorbed account's removal is not the
    /// credential's.
    pub fn current_record<'a>(&'a self, credential: &'a CredentialEntry) -> &'a CredentialEntry {
        let merged_into = self
            .account(&credential.account.name, credential.account.agent)
            .and_then(|account| account.entry.as_ref())
            .and_then(|meta| meta.merged_into.as_deref());
        let Some(target) = merged_into else {
            return credential;
        };
        self.credentials
            .iter()
            .find(|moved| {
                moved.account.name == target
                    && moved.account.agent == credential.account.agent
                    && moved.credential.id == credential.credential.id
            })
            .unwrap_or(credential)
    }

    /// Whether the merge `absorbed` records (its `merged_into`, Q82 rule 5)
    /// is into the account the vault holds under that name **now**, not into
    /// an earlier account of the name that was removed and created again.
    ///
    /// The tombstone names its target by label only, but the merge's other
    /// writes belong to the target's generation: the credentials it
    /// re-recorded under the target carry the target's `created`, and the
    /// alias it added is in that generation's entry. The merge is current
    /// while the target's present entry still has one of them: one of the
    /// absorbed account's credentials among its own ([`Self::credentials_of`],
    /// which never lists an earlier generation's), or the absorbed name among
    /// its aliases. An account created again under the target's name has
    /// neither (a new entry starts with no alias and none of the old one's
    /// credentials), so it is never joined to the old merge: the absorbed
    /// name's policies, denials, `default-accounts` and affinity records do
    /// not reach it, and a device that kept the absorbed entry reads it as
    /// removed ([`project`]). The alias alone decides when the absorbed
    /// account had no credential to move (an entry of the older format, or
    /// every credential removed before the merge); an operator who gives the
    /// new account the absorbed name as an alias joins them, as any alias
    /// does.
    pub fn merge_is_current(&self, absorbed: &RegistryVaultPayload) -> bool {
        let Some(target) = absorbed.entry.as_ref().and_then(|meta| meta.merged_into.as_deref())
        else {
            return false;
        };
        let Some(target) = self.account(target, absorbed.account.agent) else {
            return false;
        };
        if target.account.aliases.contains(&absorbed.account.name) {
            return true;
        }
        let moved: BTreeSet<&str> = self
            .credentials_of(absorbed)
            .into_iter()
            .map(|credential| credential.credential.id.as_str())
            .collect();
        self.credentials_of(target)
            .into_iter()
            .any(|credential| moved.contains(credential.credential.id.as_str()))
    }

    /// The state `credential` is in (its own, or its account's when that is
    /// later; Q88), following a merge ([`Self::current_record`]).
    pub fn effective_state_of(&self, credential: &CredentialEntry) -> EntryState {
        let record = self.current_record(credential);
        super::lifecycle::effective_state(
            self.account(&record.account.name, record.account.agent),
            record,
        )
    }

    /// The credential whose secret the **live** account envelope `payload`
    /// carries (its `entry.primary_credential`), with its effective state,
    /// when the vault records that credential as retired or removed.
    ///
    /// A consistent vault never has this shape: retiring or removing the
    /// primary credential re-derives the account entry, which then carries
    /// another reusable credential's secret or none
    /// (`specs/Vault-Account-Credentials-Operations.md` § Retire and remove at
    /// both levels). It arises when the account entry and its credential
    /// entries disagree: a retirement whose credential entry reached this
    /// vault before the re-derived account entry did, or an account entry
    /// sealed again from an older version. Whatever the cause, the secret is
    /// dead ("a retired credential never becomes active again"), so no device
    /// materializes it, and the account is listed as one without a secret
    /// here ([`project`]). `None` for a tombstone, an envelope without a
    /// secret, one naming no primary credential, or a primary the vault has
    /// no entry of (nothing says it is not active).
    pub fn inactive_carried_credential(
        &self,
        payload: &RegistryVaultPayload,
    ) -> Option<(&CredentialEntry, EntryState)> {
        if payload.tombstone || payload.credential.is_null() {
            return None;
        }
        let primary = payload.entry.as_ref()?.primary_credential.as_deref()?;
        let credential = self
            .credentials_of(payload)
            .into_iter()
            .find(|credential| credential.credential.id == primary)?;
        let state = self.effective_state_of(credential);
        (state != EntryState::Active).then_some((credential, state))
    }

    /// The status object of `credential` that its current holder wrote
    /// (`device` and `custody_since` match its holder record; Q70, Q87),
    /// the highest sequence first.
    pub fn status_of(&self, credential: &CredentialEntry) -> Option<&CredentialStatus> {
        let holder = credential.holder.as_ref()?;
        self.statuses
            .iter()
            .filter(|status| {
                status.account.name == credential.account.name
                    && status.account.agent == credential.account.agent
                    && status.credential_id == credential.credential.id
                    && status.matches_holder(holder)
            })
            .max_by_key(|status| (status.sequence, status.reported_at))
    }

    /// Every refresh-token hash recorded in the account `(name, agent)`: each
    /// credential's `family_sha256` and `handed_over_refresh_token_sha256`,
    /// and each holder's `recent_refresh_token_sha256` (Q84). A login whose
    /// refresh token hashes to one of them is a copy.
    pub fn recorded_refresh_token_hashes(
        &self,
        name: &str,
        agent: AgentSoftware,
    ) -> BTreeSet<String> {
        let mut hashes = BTreeSet::new();
        for credential in self.credentials.iter().filter(|credential| {
            credential.account.name == name && credential.account.agent == agent
        }) {
            hashes.insert(credential.credential.family_sha256.clone());
            if let Some(holder) = &credential.holder {
                hashes.insert(holder.handed_over_refresh_token_sha256.clone());
            }
        }
        if let Some(account) = self.account(name, agent) {
            if let Some(holder) = &account.holder {
                hashes.insert(holder.handed_over_refresh_token_sha256.clone());
            }
        }
        for status in self
            .statuses
            .iter()
            .filter(|status| status.account.name == name && status.account.agent == agent)
        {
            hashes.extend(status.recent_refresh_token_sha256.iter().cloned());
        }
        hashes.remove("");
        hashes
    }
}

/// The compatibility holder an account entry carries for older releases
/// (`specs/Vault-Account-Credentials.md` § The account entry): of the active
/// non-reusable credentials, the one the proxy serves with the earliest
/// `holder.since`, else the one with the earliest `holder.since`, ties by
/// credential id. Custody fields only.
pub fn compatibility_holder<'a>(
    credentials: impl IntoIterator<Item = &'a CredentialEntry>,
) -> Option<HolderRecord> {
    let mut active: Vec<&CredentialEntry> = credentials
        .into_iter()
        .filter(|credential| {
            credential.is_non_reusable()
                && credential.entry.state == EntryState::Active
                && credential.holder.is_some()
        })
        .collect();
    let key = |credential: &&CredentialEntry| {
        let holder = credential.holder.as_ref().expect("filtered on a holder");
        (
            holder.serves_or_default() != HolderServes::LlmProxy,
            holder.since,
            credential.credential.id.clone(),
        )
    };
    active.sort_by_key(key);
    active
        .first()
        .and_then(|credential| credential.holder.as_ref())
        .map(HolderRecord::custody_only)
}

/// What [`project`] changed in the registry, as `agent:name` labels.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProjectionReport {
    /// Metadata entries created for accounts this device has no secret of.
    pub listed: Vec<String>,
    /// Metadata entries removed because the vault removed the account.
    pub unlisted: Vec<String>,
}

/// Project `snapshot` into `registry` (decision Q67): every account entry
/// of the vault is listed, as a metadata entry where this device has none
/// of its secrets, and every account's `credentials` and `vault` tables are
/// recomputed. `now` stamps a new metadata entry.
pub fn project(
    registry: &mut AccountRegistry,
    snapshot: &VaultSnapshot,
    this_device: Option<&str>,
    now: DateTime<Utc>,
) -> ProjectionReport {
    let mut report = ProjectionReport::default();
    for payload in &snapshot.accounts {
        let name = &payload.account.name;
        let agent = payload.account.agent;
        let label = format!("{}:{name}", agent.cli_arg());
        let state = payload.lifecycle_state();
        let index = registry
            .accounts
            .iter()
            .position(|account| &account.name == name && account.agent == agent);

        if state == EntryState::Removed {
            let merged_into = payload.entry.as_ref().and_then(|meta| meta.merged_into.clone());
            match index {
                Some(index) if registry.accounts[index].is_metadata_entry() => {
                    registry.accounts.remove(index);
                    report.unlisted.push(label);
                }
                // An account merged into another (Q82 rule 5) whose
                // credential is on this device: the entry stays, so that the
                // key file is found where it is (a merge never moves one)
                // and a launch under the old name keeps working; it is
                // listed under the account it was merged into. A merge into
                // an earlier account of the target's name, removed and
                // created again since, is not followed
                // ([`VaultSnapshot::merge_is_current`]): the entry reads as
                // removed, like any other, and joins the new account in
                // nothing.
                Some(index) if merged_into.is_some() => {
                    let merged_into = merged_into.filter(|_| snapshot.merge_is_current(payload));
                    let account = &mut registry.accounts[index];
                    account.vault = Some(AccountVaultView {
                        state,
                        retired_at: None,
                        identity: payload.entry.as_ref().and_then(|meta| meta.identity.clone()),
                        revision: payload.entry.as_ref().map_or(0, |meta| meta.revision),
                        in_vault: true,
                        metadata_only: false,
                        unclaimed: false,
                        identity_shared_with: Vec::new(),
                        merged_into,
                    });
                }
                _ => {}
            }
            continue;
        }

        let unclaimed = !payload.tombstone && payload.is_rotating();
        // A live envelope whose secret is a credential the vault retired or
        // removed is never materialized: listed like an account without
        // a secret here (`active, no credential`).
        let dead_secret = snapshot.inactive_carried_credential(payload).is_some();
        let vault_credentials: Vec<LocalCredential> = credentials_view(payload, snapshot, state);
        let index = match index {
            Some(index) => index,
            None => {
                // A live envelope of a shareable account is materialized by
                // the pull itself (it carries its secret); one that was not
                // (an encrypted origin without a passphrase) is not listed
                // as metadata here.
                if !payload.tombstone && !unclaimed && !dead_secret {
                    continue;
                }
                let mut account = Account::new(name.clone(), agent);
                account.created = payload.account.created.min(now);
                account.last_used = now;
                account.credential_kind = payload.account.credential_kind;
                account.aliases = payload
                    .account
                    .aliases
                    .iter()
                    .filter(|alias| !registry.is_identifier_taken(alias))
                    .cloned()
                    .collect();
                account.vault = Some(AccountVaultView {
                    state,
                    retired_at: None,
                    identity: None,
                    revision: 0,
                    in_vault: true,
                    metadata_only: true,
                    unclaimed: false,
                    identity_shared_with: Vec::new(),
                    merged_into: None,
                });
                registry.accounts.push(account);
                report.listed.push(label);
                registry.accounts.len() - 1
            }
        };

        let account = &mut registry.accounts[index];
        // The account's standing record is shared through its entry
        // (`specs/Account-Onboarding.md` § Synchronised): the registry takes
        // the merge of its own record and the vault's, metadata entry or
        // not, so a record set on any device is read here.
        crate::standing::apply_vault_standing(account, payload.account.standing.as_ref());
        let metadata_only = account.is_metadata_entry();
        let meta = payload.entry.as_ref();
        account.vault = Some(AccountVaultView {
            state,
            retired_at: meta.and_then(|meta| meta.retired_at),
            identity: meta.and_then(|meta| meta.identity.clone()),
            revision: meta.map_or(0, |meta| meta.revision),
            in_vault: true,
            metadata_only,
            unclaimed,
            identity_shared_with: Vec::new(),
            merged_into: meta.and_then(|meta| meta.merged_into.clone()),
        });
        account.credentials = merge_credential_views(&account.credentials, vault_credentials);
        if !metadata_only {
            // The primary reusable credential's secret is the account
            // entry's, which the pull materializes at the account's key path.
            let key_path = format!("keys/{}/{}.json", account.name, account.agent.cli_arg());
            for credential in &mut account.credentials {
                if credential.kind == CredentialReuse::Reusable
                    && credential.primary
                    && credential.state == EntryState::Active
                    && credential.key_path.is_none()
                {
                    credential.key_path = Some(key_path.clone());
                }
            }
        }
        if metadata_only {
            // A metadata entry follows the vault: its state, its aliases and
            // the compatibility holder that keeps every launch path of this
            // and older releases away from it (they refuse an account whose
            // holder is another device).
            account.status = if state == EntryState::Retired {
                AccountStatus::Retired
            } else {
                AccountStatus::Active
            };
            account.holder = payload
                .holder
                .as_ref()
                .filter(|holder| Some(holder.device.as_str()) != this_device)
                .map(HolderRecord::custody_only);
            if account.credential_kind.is_none() {
                account.credential_kind = payload.account.credential_kind;
            }
        }
    }
    carry_merged_key_paths(registry);
    carry_vault_aliases(registry, snapshot);
    mark_shared_identities(registry);
    report
}

/// Give every account the aliases its vault entry records (an absorbed
/// account's name after a merge, Q82 rule 5, among them), unless another
/// entry of this device already uses the name (the entry of an account merged
/// away, whose key file is here, keeps it).
fn carry_vault_aliases(registry: &mut AccountRegistry, snapshot: &VaultSnapshot) {
    let listed =
        |account: &Account| account.vault.as_ref().is_none_or(|view| view.merged_into.is_none());
    let mut additions: Vec<(usize, String)> = Vec::new();
    for (index, account) in registry.accounts.iter().enumerate() {
        if !listed(account) {
            continue;
        }
        let Some(entry) = snapshot.account(&account.name, account.agent) else {
            continue;
        };
        let absorbed = absorbed_names(
            snapshot,
            account.agent,
            &account.name,
            &entry.account.aliases,
        );
        for alias in entry.account.aliases.iter().chain(&absorbed) {
            if account.has_alias(alias) || *alias == account.name {
                continue;
            }
            // A name another entry of this device uses stays that entry's,
            // an entry merged away included: a launch under the old name
            // keeps finding the key file it has.
            let taken = registry.accounts.iter().enumerate().any(|(other, candidate)| {
                other != index && (candidate.name == *alias || candidate.has_alias(alias))
            });
            if !taken {
                additions.push((index, alias.clone()));
            }
        }
    }
    for (index, alias) in additions {
        registry.accounts[index].add_alias(alias);
    }
}

/// The names merged into the vault's account `name` of `agent` along a chain
/// of merges (Q82 rule 5), and the aliases those absorbed entries carried.
///
/// A merge adds only the absorbed name to the target's aliases. After `A`
/// is merged into `B` and `B` into `C`, `C`'s entry names `B`, and `A` is
/// recorded only by the tombstones (`A`: `merged_into = B`; `B`:
/// `merged_into = C`, aliases `[A]`). Policies, `default-accounts` and
/// affinity records naming `A` must still resolve to `C`, so every removed
/// entry whose `merged_into` chain ends at `name` (or at one of
/// `target_aliases`) contributes its name and its aliases. A hop counts only
/// while its merge is into the account the vault holds under that name now
/// ([`VaultSnapshot::merge_is_current`]): when `B` was removed and created
/// again before the new `B` was merged into `C`, `A` was merged into the
/// earlier `B`, and its name never reaches `C`. Each chain is walked with a
/// visited set: a cycle of tombstones (two devices merging `A` into `B` and
/// `B` into `A` before they synced) ends at no live account and contributes
/// nothing.
fn absorbed_names(
    snapshot: &VaultSnapshot,
    agent: AgentSoftware,
    name: &str,
    target_aliases: &[String],
) -> Vec<String> {
    let merged: BTreeMap<&str, &RegistryVaultPayload> = snapshot
        .accounts
        .iter()
        .filter(|payload| {
            payload.account.agent == agent && payload.lifecycle_state() == EntryState::Removed
        })
        .filter(|payload| payload.entry.as_ref().is_some_and(|meta| meta.merged_into.is_some()))
        .map(|payload| (payload.account.name.as_str(), payload))
        .collect();
    let merged_into = |payload: &RegistryVaultPayload| -> Option<String> {
        payload.entry.as_ref().and_then(|meta| meta.merged_into.clone())
    };
    let ends_here =
        |label: &str| label == name || target_aliases.iter().any(|alias| alias == label);

    let mut absorbed: BTreeSet<String> = BTreeSet::new();
    for (start, payload) in &merged {
        let mut visited: BTreeSet<&str> = BTreeSet::new();
        let mut current: &RegistryVaultPayload = payload;
        let reaches = loop {
            if !visited.insert(current.account.name.as_str()) {
                break false;
            }
            let Some(next) = merged_into(current) else {
                break false;
            };
            if !snapshot.merge_is_current(current) {
                break false;
            }
            if ends_here(&next) {
                break true;
            }
            match merged.get(next.as_str()) {
                Some(further) => current = *further,
                None => break false,
            }
        };
        if reaches {
            absorbed.insert((*start).to_string());
            absorbed.extend(payload.account.aliases.iter().cloned());
        }
    }
    absorbed.remove(name);
    absorbed.into_iter().collect()
}

/// After a merge (Q82 rule 5) the credentials of the absorbed account are
/// listed under the account they were merged into, but a credential whose
/// secret is on this device keeps its key file where it is, under the
/// absorbed name (the merge rewrites vault entries and local registries,
/// never a key file). Its `key_path` is carried over, so the target's
/// listing says the secret is here.
fn carry_merged_key_paths(registry: &mut AccountRegistry) {
    let moved: Vec<(AgentSoftware, String, String, String)> = registry
        .accounts
        .iter()
        .filter_map(|account| {
            let target = account.vault.as_ref()?.merged_into.clone()?;
            Some(account.credentials.iter().filter_map(move |credential| {
                Some((
                    account.agent,
                    target.clone(),
                    credential.id.clone(),
                    credential.key_path.clone()?,
                ))
            }))
        })
        .flatten()
        .collect();
    for (agent, target, id, key_path) in moved {
        if let Some(credential) = registry
            .accounts
            .iter_mut()
            .filter(|account| account.agent == agent && account.name == target)
            .flat_map(|account| account.credentials.iter_mut())
            .find(|credential| {
                !id.is_empty() && credential.id == id && credential.key_path.is_none()
            })
        {
            credential.key_path = Some(key_path);
        }
    }
}

/// The credential views of `payload`'s account: its credential entries, or
/// for an older release's holder tombstone the one credential it implies
/// (Q78: held by the tombstone's holder, shown with what it has).
fn credentials_view(
    payload: &RegistryVaultPayload,
    snapshot: &VaultSnapshot,
    state: EntryState,
) -> Vec<LocalCredential> {
    let entries = snapshot.credentials_of(payload);
    if !entries.is_empty() {
        // A removed credential is gone (a deletion tombstone, Q89): not
        // listed. Removing it is also how the operator settles a credential
        // flagged `concurrent_creation` or `account_identity_mismatch`.
        return entries
            .into_iter()
            .filter(|entry| entry.entry.state != EntryState::Removed)
            .map(|entry| LocalCredential {
                concurrent_creation: entry.account.created != payload.account.created,
                ..LocalCredential::from_entry(entry, state, snapshot.status_of(entry))
            })
            .collect();
    }
    if payload.entry.is_none() && payload.is_holder_tombstone() {
        let holder = payload.holder.as_ref().map(HolderRecord::custody_only);
        return vec![LocalCredential {
            label: holder
                .as_ref()
                .map(|holder| holder.device_name.clone().unwrap_or_else(|| holder.device.clone()))
                .unwrap_or_default(),
            kind: CredentialReuse::NonReusable,
            credential_kind: payload.account.credential_kind,
            holder,
            state,
            in_vault: true,
            ..LocalCredential::default()
        }];
    }
    Vec::new()
}

/// The vault's credential views, with this device's own records kept: a
/// record whose secret is here keeps its `key_path` (merged into the
/// vault's view of the same id), and one the vault does not have yet stays,
/// `in_vault = false`.
fn merge_credential_views(
    local: &[LocalCredential],
    vault: Vec<LocalCredential>,
) -> Vec<LocalCredential> {
    let mut merged = vault;
    for own in local.iter().filter(|credential| credential.key_path.is_some()) {
        match merged
            .iter_mut()
            .find(|credential| !own.id.is_empty() && credential.id == own.id)
        {
            Some(credential) => {
                credential.key_path = own.key_path.clone();
                // A re-authentication here (Q85) the vault has not recorded yet:
                // the new family stays until the next publish records it.
                if !own.family_sha256.is_empty()
                    && own.family_sha256 != credential.family_sha256
                    && own.minted_at > credential.minted_at
                {
                    credential.family_sha256 = own.family_sha256.clone();
                    credential.minted_at = own.minted_at;
                    if !own.provider_account_sha256.is_empty() {
                        credential.provider_account_sha256 = own.provider_account_sha256.clone();
                    }
                }
            }
            None => {
                let mut kept = own.clone();
                kept.in_vault = false;
                merged.push(kept);
            }
        }
    }
    merged
}

/// Fill `identity_shared_with`: the other active accounts of an agent whose
/// claimed identity is the same (Q82 rule 5). Nothing is merged.
fn mark_shared_identities(registry: &mut AccountRegistry) {
    let mut by_identity: BTreeMap<(&'static str, String), Vec<String>> = BTreeMap::new();
    for account in &registry.accounts {
        let Some(view) = &account.vault else { continue };
        let Some(identity) = view.identity.as_ref().filter(|identity| {
            identity.source == IdentitySource::Claims
                && !identity.provider_account_sha256.is_empty()
        }) else {
            continue;
        };
        if view.state != EntryState::Active || view.merged_into.is_some() {
            continue;
        }
        by_identity
            .entry((
                account.agent.cli_arg(),
                identity.provider_account_sha256.clone(),
            ))
            .or_default()
            .push(account.name.clone());
    }
    for account in &mut registry.accounts {
        let agent = account.agent;
        let name = account.name.clone();
        let Some(view) = account.vault.as_mut() else {
            continue;
        };
        view.identity_shared_with = view
            .identity
            .as_ref()
            .filter(|identity| identity.source == IdentitySource::Claims)
            .and_then(|identity| {
                by_identity.get(&(agent.cli_arg(), identity.provider_account_sha256.clone()))
            })
            .map(|names| names.iter().filter(|other| **other != name).cloned().collect())
            .unwrap_or_default();
    }
}

/// The credential this device would use for `account` (§ Local registry,
/// "The active credential"): of the credentials whose secret is here, first
/// a non-reusable one in state `ok` (served by the proxy on the custodian),
/// the most recently refreshed first; then the primary reusable one; then
/// another reusable one.
pub fn active_credential<'a>(
    account: &'a Account,
    this_device: Option<&str>,
) -> Option<&'a LocalCredential> {
    let usable: Vec<&LocalCredential> = account
        .credentials
        .iter()
        .filter(|credential| credential.secret_here() && credential.state == EntryState::Active)
        .collect();
    let healthy = |credential: &&&LocalCredential| {
        credential
            .holder_state
            .as_ref()
            .is_none_or(|state| matches!(state.state.as_str(), "ok" | "active" | "refreshing"))
    };
    let mut non_reusable: Vec<&&LocalCredential> = usable
        .iter()
        .filter(|credential| {
            credential.kind == CredentialReuse::NonReusable && credential.is_held_by(this_device)
        })
        .filter(healthy)
        .collect();
    non_reusable.sort_by_key(|credential| {
        std::cmp::Reverse(credential.holder_state.as_ref().map(|state| state.since))
    });
    if let Some(first) = non_reusable.first() {
        return Some(first);
    }
    usable
        .iter()
        .find(|credential| credential.kind == CredentialReuse::Reusable && credential.primary)
        .or_else(|| usable.iter().find(|credential| credential.kind == CredentialReuse::Reusable))
        .copied()
}

/// One credential as `ah credentials list --json` and the `status` JSON show
/// it (`specs/Vault-Account-Credentials-Operations.md` § CLI presentation).
/// No field can carry a secret.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CredentialListEntry {
    pub id: String,
    pub label: String,
    pub kind: CredentialReuse,
    pub credential_kind: Option<CredentialKind>,
    pub state: EntryState,
    pub minted_at: Option<DateTime<Utc>>,
    pub minted_by: Option<MintedBy>,
    pub holder: Option<HolderListView>,
    pub holder_state: Option<HolderStateListView>,
    pub secret_here: bool,
    pub active_here: bool,
    /// `retired` when this device keeps a retired copy of it.
    pub local_copy: Option<String>,
    pub in_vault: bool,
    /// Why the credential needs the operator, when it does:
    /// `account_identity_mismatch` (its own identity, read from its claims,
    /// is another provider account than the account's; Q82 rule 1) or
    /// `concurrent_creation` (recorded under a creation of the account's
    /// name made on another device before it saw the vault's entry; listed,
    /// never dropped). `None` normally.
    pub conflict: Option<String>,
    /// Whether it is a member of the account's pool (VAR-AREQ3, Q124,
    /// Q126; [`super::pool::is_pool_member`]): a non-reusable credential,
    /// active and recorded in the vault. A reusable credential never is.
    /// Absent (read as `false`) in a listing from a release before the pool.
    #[serde(default)]
    pub pool_member: bool,
}

/// The holder of a credential as listed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HolderListView {
    pub device: String,
    pub device_name: Option<String>,
    pub this_device: bool,
    pub serves: HolderServes,
    pub custody: super::entry::HolderCustody,
    pub since: DateTime<Utc>,
    pub handover_from: Option<String>,
}

/// The holder's last report as listed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HolderStateListView {
    pub state: String,
    pub since: DateTime<Utc>,
    pub reported_at: DateTime<Utc>,
}

/// The listed credentials of `account` on this device. A login this device
/// stores under the account (`legacy_key_present`) that no credential of
/// the vault's view accounts for (the account was not synced yet, or the
/// publish withheld the login) is listed as one more credential, not yet in
/// the vault.
pub fn credential_list_entries(
    account: &Account,
    this_device: Option<&str>,
    legacy_key_present: bool,
) -> Vec<CredentialListEntry> {
    // A login this device stores that the vault has not recorded (a device
    // that has not synced yet, or a login the publish withheld:
    // `identity_assertion_required`, `account_name_taken`) is listed too, as
    // not yet in the vault, beside the credentials the vault records.
    let unrecorded_login_here = legacy_key_present
        && !account.is_metadata_entry()
        && !account.credentials.iter().any(LocalCredential::secret_here);
    let implicit;
    let credentials: &[LocalCredential] = if unrecorded_login_here {
        implicit = account
            .credentials
            .iter()
            .cloned()
            .chain([LocalCredential {
                label: this_device_label(account),
                kind: if account.credential_kind == Some(CredentialKind::RotatingToken)
                    || account.holder.is_some()
                {
                    CredentialReuse::NonReusable
                } else {
                    CredentialReuse::Reusable
                },
                credential_kind: account.credential_kind,
                holder: account.holder.as_ref().map(HolderRecord::custody_only),
                state: if account.status == AccountStatus::Retired {
                    EntryState::Retired
                } else {
                    EntryState::Active
                },
                key_path: Some(String::new()),
                ..LocalCredential::default()
            }])
            .collect::<Vec<_>>();
        &implicit
    } else {
        &account.credentials
    };
    let active = active_credential(account, this_device).map(|credential| credential.id.clone());
    let retired_copy_of = (account.status == AccountStatus::Retired
        && !account.is_metadata_entry())
    .then(|| account.holder.as_ref().map(|holder| holder.device.clone()))
    .flatten();
    credentials
        .iter()
        .map(|credential| CredentialListEntry {
            id: credential.id.clone(),
            label: credential.label.clone(),
            kind: credential.kind,
            credential_kind: credential.credential_kind,
            state: credential.state,
            minted_at: credential.minted_at,
            minted_by: credential.minted_by,
            holder: credential.holder.as_ref().map(|holder| HolderListView {
                device: holder.device.clone(),
                device_name: holder.device_name.clone(),
                this_device: Some(holder.device.as_str()) == this_device,
                serves: holder.serves_or_default(),
                custody: holder.custody.unwrap_or(super::entry::HolderCustody::Held),
                since: holder.since,
                handover_from: holder.handover_from.clone(),
            }),
            holder_state: credential.holder_state.as_ref().map(|state| HolderStateListView {
                state: state.state.clone(),
                since: state.since,
                reported_at: state.reported_at,
            }),
            secret_here: credential.secret_here(),
            active_here: credential.secret_here()
                && active.as_deref().is_some_and(|id| id == credential.id),
            local_copy: retired_copy_of
                .as_deref()
                .filter(|device| {
                    credential.holder.as_ref().is_some_and(|holder| holder.device == *device)
                })
                .map(|_| "retired".to_string()),
            in_vault: credential.in_vault,
            conflict: credential_conflict(account, credential),
            pool_member: super::pool::is_pool_member(
                credential.kind,
                credential.state,
                credential.in_vault,
            ),
        })
        .collect()
}

/// The `conflict` of `credential`, a credential of `account` (see
/// [`CredentialListEntry::conflict`]).
fn credential_conflict(account: &Account, credential: &LocalCredential) -> Option<String> {
    let claimed =
        account
            .vault
            .as_ref()
            .and_then(|view| view.identity.as_ref())
            .filter(|identity| {
                identity.source == IdentitySource::Claims
                    && !identity.provider_account_sha256.is_empty()
            });
    if let Some(identity) = claimed {
        if !credential.provider_account_sha256.is_empty()
            && credential.provider_account_sha256 != identity.provider_account_sha256
        {
            return Some("account_identity_mismatch".to_string());
        }
    }
    credential.concurrent_creation.then(|| "concurrent_creation".to_string())
}

/// The vault devices this device knows to be the **custodian** (the store
/// the remote LLM proxy serves): every holder of an active credential the
/// proxy serves (`serves = "llm-proxy"`), and `this_custodian`, this
/// device's own id when its store is the proxy store. Nothing in the vault
/// marks the custodian itself, so a credential the custodian holds without
/// serving it (`serves = "device"`, the Free login of migration step 4) is
/// told apart by its holder: `list` shows it `held by <custodian>, not
/// served`.
pub fn custodian_devices<'a>(
    accounts: impl IntoIterator<Item = &'a Account>,
    this_custodian: Option<&str>,
) -> BTreeSet<String> {
    let mut devices: BTreeSet<String> = accounts
        .into_iter()
        .flat_map(|account| account.credentials.iter())
        .filter(|credential| credential.state == EntryState::Active)
        .filter_map(|credential| credential.holder.as_ref())
        .filter(|holder| holder.serves_or_default() == HolderServes::LlmProxy)
        .map(|holder| holder.device.clone())
        .collect();
    devices.extend(this_custodian.map(str::to_string));
    devices
}

/// The label of the login a device stores under `account` before the vault
/// recorded it: its holder's name, else `this device`.
fn this_device_label(account: &Account) -> String {
    account
        .holder
        .as_ref()
        .and_then(|holder| holder.device_name.clone())
        .unwrap_or_else(|| "this-device".to_string())
}

/// The account-level fields `list --json` adds (Q90): `state`, `identity`
/// (the source only, never the hash), `plan`, `limits`, `in_vault`,
/// `identity_shared_with`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AccountListFields {
    pub state: EntryState,
    pub identity: IdentitySource,
    pub plan: Option<String>,
    /// Q79's limit summary; `None` until the status objects carry windows
    /// (the account-limits store remains the detailed source).
    pub limits: Option<serde_json::Value>,
    pub in_vault: bool,
    pub identity_shared_with: Vec<String>,
    /// The vault holds an older release's sealed copy with no holder (Q78).
    pub unclaimed: bool,
}

impl AccountListFields {
    /// The fields of `account`.
    pub fn of(account: &Account) -> Self {
        let view = account.vault.as_ref();
        let state = match view {
            Some(view) => view.state,
            None if account.status == AccountStatus::Retired => EntryState::Retired,
            None => EntryState::Active,
        };
        let plan = account
            .credentials
            .iter()
            .filter_map(|credential| {
                Some((
                    credential.holder_state.as_ref()?.reported_at,
                    credential.plan.clone()?,
                ))
            })
            .max_by_key(|(reported_at, _)| *reported_at)
            .map(|(_, plan)| plan)
            .or_else(|| account.telemetry.plan_tier.clone());
        Self {
            state,
            identity: view
                .and_then(|view| view.identity.as_ref())
                .map_or(IdentitySource::Unknown, |identity| identity.source),
            plan,
            limits: None,
            in_vault: view.is_some_and(|view| view.in_vault),
            identity_shared_with: view
                .map(|view| view.identity_shared_with.clone())
                .unwrap_or_default(),
            unclaimed: view.is_some_and(|view| view.unclaimed),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils::TestLog;
    use crate::vault_account::entry::{
        ACCOUNT_CREDENTIAL_FORMAT, AccountEntryMeta, CredentialAccountRef, CredentialEntryMeta,
        CredentialInfo, HolderCustody,
    };
    use chrono::TimeZone as _;

    fn at(hour: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 10, 26, hour, 0, 0).unwrap()
    }

    fn holder(device: &str, since: u32, serves: HolderServes) -> HolderRecord {
        let mut holder = HolderRecord::new(device, "");
        holder.since = at(since);
        holder.serves = Some(serves);
        holder.custody = Some(HolderCustody::Held);
        holder.device_name = Some(format!("{device}-name"));
        holder
    }

    fn credential(id: &str, holder: HolderRecord) -> CredentialEntry {
        CredentialEntry {
            format: ACCOUNT_CREDENTIAL_FORMAT.into(),
            account: CredentialAccountRef {
                name: "work-a".into(),
                agent: AgentSoftware::Codex,
                created: at(1),
            },
            credential: CredentialInfo {
                id: id.into(),
                label: holder.device_name.clone().unwrap(),
                kind: CredentialReuse::NonReusable,
                credential_kind: Some(CredentialKind::RotatingToken),
                minted_at: holder.since,
                minted_on: holder.device.clone(),
                minted_by: MintedBy::Migration,
                family_sha256: format!("family-{id}"),
                provider_account_sha256: String::new(),
            },
            holder: Some(holder),
            secret: None,
            secret_in: None,
            entry: CredentialEntryMeta {
                revision: 1,
                state: EntryState::Active,
                retired_at: None,
                updated_at: at(2),
                updated_by: "dev".into(),
            },
        }
    }

    fn account_entry(credentials: &[&CredentialEntry]) -> RegistryVaultPayload {
        let mut account = Account::new("work-a".into(), AgentSoftware::Codex);
        account.created = at(1);
        let holder = compatibility_holder(credentials.iter().copied()).unwrap();
        let mut payload = RegistryVaultPayload::tombstone(&account, holder);
        payload.entry = Some(AccountEntryMeta::first(
            "dev-custodian",
            AccountIdentity::unknown("openai-chatgpt"),
            at(2),
        ));
        payload
    }

    /// The compatibility holder is the proxy-served credential with the
    /// earliest `since`, else the earliest of all, ties by id.
    #[test]
    fn the_compatibility_holder_prefers_the_proxy_then_the_earliest() {
        let _log = TestLog::new("vault_view_compat_holder");
        let laptop = credential(
            "c-000000000002",
            holder("dev-laptop", 3, HolderServes::Device),
        );
        let proxy = credential(
            "c-000000000001",
            holder("dev-custodian", 5, HolderServes::LlmProxy),
        );
        assert_eq!(
            compatibility_holder([&laptop, &proxy]).unwrap().device,
            "dev-custodian"
        );
        assert_eq!(
            compatibility_holder([&laptop]).unwrap().device,
            "dev-laptop"
        );
        let mut retired = proxy.clone();
        retired.entry.state = EntryState::Retired;
        assert_eq!(
            compatibility_holder([&laptop, &retired]).unwrap().device,
            "dev-laptop"
        );
    }

    /// A device with no secret of an account gets a metadata entry: the
    /// account and its credentials, a holder record of another device (so
    /// no launch path uses it) and no key file.
    #[test]
    fn a_device_without_a_secret_lists_a_metadata_entry() {
        let log = TestLog::new("vault_view_metadata_entry");
        let proxy = credential(
            "c-000000000001",
            holder("dev-custodian", 5, HolderServes::LlmProxy),
        );
        let laptop = credential(
            "c-000000000002",
            holder("dev-laptop", 3, HolderServes::Device),
        );
        let snapshot = VaultSnapshot {
            accounts: vec![account_entry(&[&proxy, &laptop])],
            credentials: vec![proxy.clone(), laptop.clone()],
            statuses: Vec::new(),
        };
        let mut registry = AccountRegistry::new();
        let report = project(&mut registry, &snapshot, Some("dev-b"), at(9));
        log.append(format!("{report:?}"));
        assert_eq!(report.listed, vec!["codex:work-a".to_string()]);
        let account = &registry.accounts[0];
        assert!(account.is_metadata_entry());
        assert_eq!(account.status, AccountStatus::Active);
        assert_eq!(account.holder.as_ref().unwrap().device, "dev-custodian");
        assert_eq!(account.credentials.len(), 2);
        assert!(account.credentials.iter().all(|credential| !credential.secret_here()));
        let listed = credential_list_entries(account, Some("dev-b"), false);
        assert!(
            listed
                .iter()
                .all(|credential| !credential.secret_here && !credential.active_here)
        );
        assert_eq!(
            listed[0].holder.as_ref().unwrap().serves,
            HolderServes::Device
        );

        // Projecting again changes nothing.
        let before = registry.accounts.clone();
        let again = project(&mut registry, &snapshot, Some("dev-b"), at(10));
        assert!(again.listed.is_empty());
        assert_eq!(registry.accounts, before);

        // On the laptop, its own record keeps its key path and is the
        // active credential; its account is not a metadata entry.
        let mut laptop_registry = AccountRegistry::new();
        let mut own = Account::new("work-a".into(), AgentSoftware::Codex);
        own.credentials = vec![LocalCredential {
            id: "c-000000000002".into(),
            key_path: Some("keys/work-a/codex.json".into()),
            ..LocalCredential::default()
        }];
        laptop_registry.accounts.push(own);
        project(&mut laptop_registry, &snapshot, Some("dev-laptop"), at(9));
        let account = &laptop_registry.accounts[0];
        assert!(!account.is_metadata_entry());
        assert!(
            account.holder.is_none(),
            "a device's own login gets no holder record"
        );
        let own = account.credentials.iter().find(|c| c.id == "c-000000000002").unwrap();
        assert_eq!(own.key_path.as_deref(), Some("keys/work-a/codex.json"));
        assert_eq!(
            active_credential(account, Some("dev-laptop")).map(|c| c.id.as_str()),
            Some("c-000000000002")
        );
    }

    /// A live account envelope whose secret is a credential the vault
    /// retired (an account entry sealed again from its version before the
    /// retirement) carries a dead secret: it is named, and the account is
    /// listed without a secret rather than skipped as "materialized by the
    /// pull". The same envelope with its credential active, or naming no
    /// primary, is not affected.
    #[test]
    fn a_live_envelope_of_a_retired_credential_is_listed_without_its_secret() {
        let log = TestLog::new("vault_view_dead_secret");
        let mut account = Account::new("setup".into(), AgentSoftware::Claude);
        account.created = at(1);
        account.credential_kind = Some(CredentialKind::LongLivedIssuedToken);
        let mut primary = credential("c-0000000000a1", holder("dev-a", 3, HolderServes::Device));
        primary.account.name = "setup".into();
        primary.account.agent = AgentSoftware::Claude;
        primary.credential.kind = CredentialReuse::Reusable;
        primary.credential.credential_kind = Some(CredentialKind::LongLivedIssuedToken);
        primary.holder = None;
        primary.secret_in = Some(SECRET_IN_ACCOUNT_ENTRY.into());
        let mut envelope = RegistryVaultPayload::from_account(
            &account,
            serde_json::json!({ "token": "sk-ant-oat01-invented-view-test" }),
            None,
        );
        let mut meta =
            AccountEntryMeta::first("dev-a", AccountIdentity::unknown("anthropic"), at(2));
        meta.primary_credential = Some(primary.credential.id.clone());
        envelope.entry = Some(meta);
        assert!(
            !envelope.tombstone && !envelope.is_rotating(),
            "a live, shareable envelope"
        );

        // Active: the secret is live, and the pull materializes it.
        let mut snapshot = VaultSnapshot {
            accounts: vec![envelope.clone()],
            credentials: vec![primary.clone()],
            statuses: Vec::new(),
        };
        assert!(snapshot.inactive_carried_credential(&envelope).is_none());
        let mut registry = AccountRegistry::new();
        assert!(project(&mut registry, &snapshot, Some("dev-b"), at(9)).listed.is_empty());

        // Retired (and removed): named, and listed as a metadata entry.
        for state in [EntryState::Retired, EntryState::Removed] {
            let mut retired = primary.clone();
            retired.entry.state = state;
            retired.secret_in = None;
            snapshot.credentials = vec![retired];
            let (dead, effective) =
                snapshot.inactive_carried_credential(&envelope).expect("a dead secret");
            assert_eq!(dead.credential.id, "c-0000000000a1");
            assert_eq!(effective, state);
            let mut registry = AccountRegistry::new();
            let report = project(&mut registry, &snapshot, Some("dev-b"), at(9));
            log.append(format!("{state:?}: {report:?}"));
            assert_eq!(report.listed, vec!["claude:setup".to_string()]);
            assert!(registry.accounts[0].is_metadata_entry());
            assert!(
                registry.accounts[0]
                    .credentials
                    .iter()
                    .all(|credential| !credential.secret_here())
            );
        }

        // No primary named, or one the vault has no entry of: not decided.
        let mut unnamed = envelope.clone();
        unnamed.entry.as_mut().unwrap().primary_credential = None;
        assert!(snapshot.inactive_carried_credential(&unnamed).is_none());
        snapshot.credentials.clear();
        assert!(snapshot.inactive_carried_credential(&envelope).is_none());
    }

    #[test]
    fn a_removed_account_unlists_its_metadata_entry_only() {
        let _log = TestLog::new("vault_view_removed");
        let proxy = credential(
            "c-000000000001",
            holder("dev-custodian", 5, HolderServes::LlmProxy),
        );
        let mut snapshot = VaultSnapshot {
            accounts: vec![account_entry(&[&proxy])],
            credentials: vec![proxy],
            statuses: Vec::new(),
        };
        let mut registry = AccountRegistry::new();
        let mut local_only = Account::new("other".into(), AgentSoftware::Codex);
        local_only.status = AccountStatus::Active;
        registry.accounts.push(local_only);
        project(&mut registry, &snapshot, Some("dev-b"), at(9));
        assert_eq!(registry.accounts.len(), 2);
        let removal = {
            let mut account = Account::new("work-a".into(), AgentSoftware::Codex);
            account.created = at(1);
            RegistryVaultPayload::deletion_tombstone(&account, at(8))
        };
        snapshot.accounts = vec![removal];
        let report = project(&mut registry, &snapshot, Some("dev-b"), at(10));
        assert_eq!(report.unlisted, vec!["codex:work-a".to_string()]);
        assert_eq!(registry.accounts.len(), 1);
        assert_eq!(registry.accounts[0].name, "other");
    }

    /// Two accounts of one claimed identity are reported to each other and
    /// stay two accounts.
    #[test]
    fn accounts_sharing_an_identity_are_reported_not_merged() {
        let _log = TestLog::new("vault_view_shared_identity");
        let identity = AccountIdentity {
            provider_account_sha256: "77".repeat(32),
            source: IdentitySource::Claims,
            limit_provider: "openai-chatgpt".into(),
        };
        let mut accounts = Vec::new();
        for name in ["work-a", "work-b"] {
            let mut account = Account::new(name.into(), AgentSoftware::Codex);
            account.created = at(1);
            let mut payload = RegistryVaultPayload::tombstone(
                &account,
                holder("dev-custodian", 2, HolderServes::LlmProxy),
            );
            payload.entry = Some(AccountEntryMeta::first(
                "dev-custodian",
                identity.clone(),
                at(2),
            ));
            accounts.push(payload);
        }
        let snapshot = VaultSnapshot {
            accounts,
            ..VaultSnapshot::default()
        };
        let mut registry = AccountRegistry::new();
        project(&mut registry, &snapshot, Some("dev-b"), at(9));
        assert_eq!(registry.accounts.len(), 2);
        let shared: Vec<Vec<String>> = registry
            .accounts
            .iter()
            .map(|account| AccountListFields::of(account).identity_shared_with)
            .collect();
        assert_eq!(
            shared,
            vec![vec!["work-b".to_string()], vec!["work-a".to_string()]]
        );
    }

    /// VAR-AREQ1: a credential recorded under a concurrent creation of the
    /// name (its account `created` later than the entry's) is listed under
    /// the account, flagged; one of an earlier, removed generation is not.
    #[test]
    fn a_concurrent_creations_credentials_are_listed_and_flagged() {
        let log = TestLog::new("vault_view_concurrent_creation");
        let first = credential("c-000000000001", holder("dev-a", 3, HolderServes::Device));
        let mut second = credential("c-000000000002", holder("dev-b", 4, HolderServes::Device));
        second.account.created = at(2);
        let mut earlier_generation =
            credential("c-000000000003", holder("dev-c", 0, HolderServes::Device));
        earlier_generation.account.created = at(0);
        let snapshot = VaultSnapshot {
            accounts: vec![account_entry(&[&first])],
            credentials: vec![first, second, earlier_generation],
            statuses: Vec::new(),
        };
        let mut registry = AccountRegistry::new();
        project(&mut registry, &snapshot, Some("dev-x"), at(9));
        let account = &registry.accounts[0];
        let listed = credential_list_entries(account, Some("dev-x"), false);
        log.append(format!("{listed:?}"));
        let ids: Vec<&str> = listed.iter().map(|credential| credential.id.as_str()).collect();
        assert_eq!(ids, ["c-000000000001", "c-000000000002"]);
        assert_eq!(listed[0].conflict, None);
        assert_eq!(listed[1].conflict.as_deref(), Some("concurrent_creation"));
    }

    /// A credential whose own claimed identity differs from the account's is
    /// listed `account_identity_mismatch`; a login this device stores that
    /// the vault has not recorded is listed beside the vault's credentials.
    #[test]
    fn mismatched_and_unrecorded_credentials_are_listed() {
        let _log = TestLog::new("vault_view_mismatch_unrecorded");
        let mut proxy = credential(
            "c-000000000001",
            holder("dev-custodian", 5, HolderServes::LlmProxy),
        );
        proxy.credential.provider_account_sha256 = "22".repeat(32);
        let mut entry = account_entry(&[&proxy]);
        entry.entry.as_mut().unwrap().identity = Some(AccountIdentity {
            provider_account_sha256: "11".repeat(32),
            source: IdentitySource::Claims,
            limit_provider: "openai-chatgpt".into(),
        });
        let snapshot = VaultSnapshot {
            accounts: vec![entry],
            credentials: vec![proxy],
            statuses: Vec::new(),
        };
        let mut registry = AccountRegistry::new();
        registry.accounts.push(Account::new("work-a".into(), AgentSoftware::Codex));
        project(&mut registry, &snapshot, Some("dev-laptop"), at(9));
        let account = &registry.accounts[0];
        assert!(!account.is_metadata_entry());
        let listed = credential_list_entries(account, Some("dev-laptop"), true);
        assert_eq!(listed.len(), 2, "{listed:?}");
        assert_eq!(
            listed[0].conflict.as_deref(),
            Some("account_identity_mismatch")
        );
        assert!(listed[1].secret_here && !listed[1].in_vault);
        // Without the key file, only the vault's credential.
        assert_eq!(
            credential_list_entries(account, Some("dev-laptop"), false).len(),
            1
        );
    }

    /// The custodian is told apart by the credentials the proxy serves, or
    /// by this device's own proxy store.
    #[test]
    fn custodians_are_the_holders_the_proxy_serves_from() {
        let _log = TestLog::new("vault_view_custodians");
        let mut account = Account::new("work-a".into(), AgentSoftware::Codex);
        account.credentials = vec![
            LocalCredential {
                holder: Some(holder("dev-custodian", 1, HolderServes::LlmProxy)),
                ..LocalCredential::default()
            },
            LocalCredential {
                holder: Some(holder("dev-laptop", 1, HolderServes::Device)),
                ..LocalCredential::default()
            },
            LocalCredential {
                holder: Some(holder("dev-old-proxy", 1, HolderServes::LlmProxy)),
                state: EntryState::Retired,
                ..LocalCredential::default()
            },
        ];
        let custodians = custodian_devices([&account], None);
        assert_eq!(
            custodians.into_iter().collect::<Vec<_>>(),
            ["dev-custodian"]
        );
        assert!(
            custodian_devices(std::iter::empty::<&Account>(), Some("dev-self"))
                .contains("dev-self")
        );
    }
}
