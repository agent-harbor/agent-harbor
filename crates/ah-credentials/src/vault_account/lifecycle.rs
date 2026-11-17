// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Retire and remove at both levels, and the account entry derived from its
//! credentials (`specs/Vault-Account-Credentials-Operations.md` § Retire and
//! remove at both levels, decision Q89; `specs/Vault-Account-Credentials.md`
//! § The account entry, decision Q83).
//!
//! Every function here is pure: it computes the next version of an entry,
//! and the CLI seals it (`ah-cli`'s `credentials::vault_accounts`).
//!
//! | Command | Effect on the vault |
//! | --- | --- |
//! | `retire <account>` | the account entry `retired` (a deletion-tombstone shape older releases apply as a removal); every credential of it is retired too, because account state dominates ([`effective_state`]) |
//! | `retire <account>/<credential>` | the credential entry `retired`, its reusable secret dropped; the account entry re-derived (another reusable credential becomes primary, the oldest first) |
//! | `remove <account>` | deletion tombstones over the account entry and every credential entry and status object of it |
//! | `remove <account>/<credential>` | a deletion tombstone over that credential entry and its status object |
//!
//! The holder of a non-reusable credential deletes its secret at its next
//! sync when the credential's effective state is not `active`.

use chrono::{DateTime, Utc};
use serde_json::Value;

use super::entry::{
    AccountEntryMeta, CredentialEntry, CredentialStatus, EntryState, SECRET_IN_ACCOUNT_ENTRY,
};
use super::identity::AccountIdentity;
use super::merge::MergeStamp;
use super::view::compatibility_holder;
use crate::types::{Account, AccountStatus, HolderRecord};
use crate::vault_payload::RegistryVaultPayload;

/// The state a credential is in: its own, or its account's when that is
/// later (Q88: account state dominates its credentials). A credential of an
/// earlier generation than the account entry (the name was removed and
/// added again) is removed: its generation is gone.
pub fn effective_state(
    account: Option<&RegistryVaultPayload>,
    credential: &CredentialEntry,
) -> EntryState {
    match account {
        None => credential.entry.state,
        Some(account) if credential.account.created < account.account.created => {
            EntryState::Removed
        }
        Some(account) => credential.entry.state.max(account.lifecycle_state()),
    }
}

/// `credential` moved to `state` (`retired` or `removed`) by the device of
/// `stamp`: the revision advances, a reusable secret is dropped, and the
/// holder record stays for display (a removed credential's too, so that its
/// holder recognizes its own credential at its next sync).
pub fn credential_with_state(
    credential: &CredentialEntry,
    state: EntryState,
    stamp: &MergeStamp,
) -> CredentialEntry {
    let mut next = credential.clone();
    if next.entry.state >= state {
        return next;
    }
    next.entry.state = state;
    next.entry.retired_at = next.entry.retired_at.or(Some(stamp.now));
    next.entry.revision += 1;
    next.entry.updated_at = stamp.now;
    next.entry.updated_by = stamp.device.clone();
    next.secret = None;
    next.secret_in = None;
    next
}

/// The account entry `payload` moved to `state` (`retired` or `removed`)
/// by the device of `stamp`. Both are written as a deletion tombstone (no
/// secret), so that an older release applies a removal and never reseals a
/// shareable credential over it (Q68); a retired entry keeps its last
/// holder for display.
pub fn account_with_state(
    payload: &RegistryVaultPayload,
    state: EntryState,
    stamp: &MergeStamp,
) -> RegistryVaultPayload {
    let mut next = payload.clone();
    let mut meta = payload.entry.clone().unwrap_or_else(|| AccountEntryMeta {
        revision: 0,
        state: payload.lifecycle_state(),
        retired_at: None,
        updated_at: stamp.now,
        updated_by: String::new(),
        descriptive_updated_at: None,
        identity: None,
        primary_credential: None,
        merged_into: None,
    });
    if meta.state >= state {
        return next;
    }
    let at = stamp.now;
    meta.state = state;
    meta.retired_at = meta.retired_at.or(Some(at));
    meta.revision += 1;
    meta.updated_at = at;
    meta.updated_by = stamp.device.clone();
    meta.primary_credential = None;
    next.credential = Value::Null;
    next.tombstone = true;
    next.deleted_at = Some(at);
    next.expires_at = None;
    next.last_refresh = Some(at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true));
    next.handover_to = None;
    next.account.status = AccountStatus::Active;
    next.holder = if state == EntryState::Removed {
        None
    } else {
        next.holder.as_ref().map(HolderRecord::custody_only)
    };
    next.entry = Some(meta);
    next
}

/// The status object of a removed credential: a tombstone over it (Q89),
/// `holder_state.state = "removed"`, the next sequence of its custody so
/// that no reader keeps an earlier report. Its recent refresh-token hashes
/// stay: they are what tells a copy of the removed credential (Q84).
pub fn removed_status(status: &CredentialStatus, now: DateTime<Utc>) -> CredentialStatus {
    let mut next = status.clone();
    next.sequence += 1;
    next.reported_at = now;
    next.holder_state.state = "removed".to_string();
    next.holder_state.since = now;
    next.holder_state.reason = String::new();
    next.plan = None;
    next.limits = Vec::new();
    next
}

/// The holders a retire or remove of `credentials` destroys a login of on
/// another device (Q73's confirmation, kept by Q89): the holder of each
/// active non-reusable credential that is not `this_device`.
pub fn holders_elsewhere<'a>(
    credentials: impl IntoIterator<Item = &'a CredentialEntry>,
    this_device: Option<&str>,
) -> Vec<HolderRecord> {
    let mut holders: Vec<HolderRecord> = Vec::new();
    for credential in credentials {
        if !credential.is_non_reusable() || credential.entry.state != EntryState::Active {
            continue;
        }
        let Some(holder) = credential.holder.as_ref() else {
            continue;
        };
        if Some(holder.device.as_str()) == this_device
            || holders.iter().any(|known| known.device == holder.device)
        {
            continue;
        }
        holders.push(holder.custody_only());
    }
    holders
}

/// What [`derive_account_entry`] needs.
#[derive(Debug, Clone, Copy)]
pub struct DeriveInput<'a> {
    /// The vault's current entry of the account (any shape; `None` for a
    /// first record).
    pub base: Option<&'a RegistryVaultPayload>,
    /// The registry's view of the account, for a first record's shape.
    pub shape: &'a Account,
    /// Every credential entry of the account's generation.
    pub credentials: &'a [CredentialEntry],
    /// The identity to record (set once, Q82 rule 4; the caller merged it).
    pub identity: Option<&'a AccountIdentity>,
}

/// `payload` (an account entry) with its standing record merged with
/// `standing` (the registry's record; `crate::standing::merge_standing`),
/// at the next revision, written by `stamp`'s device. `None` when the merge
/// leaves the entry's record as it is (nothing to write). Any device may
/// write it, as any device may retire an account: the record is the
/// account's, not a credential's (`specs/Account-Onboarding.md`
/// § Synchronised). A retired or removed entry is not rewritten.
pub fn account_with_standing(
    payload: &RegistryVaultPayload,
    standing: Option<&crate::standing::AccountStanding>,
    stamp: &MergeStamp,
) -> Option<RegistryVaultPayload> {
    if payload.lifecycle_state() != EntryState::Active {
        return None;
    }
    let mut next = payload.clone();
    if !next.absorb_standing(standing) {
        return None;
    }
    let mut meta = payload.entry.clone().unwrap_or_else(|| AccountEntryMeta {
        revision: 0,
        state: payload.lifecycle_state(),
        retired_at: None,
        updated_at: stamp.now,
        updated_by: String::new(),
        descriptive_updated_at: None,
        identity: None,
        primary_credential: None,
        merged_into: None,
    });
    meta.revision += 1;
    meta.updated_at = stamp.now;
    meta.updated_by = stamp.device.clone();
    next.entry = Some(meta);
    Some(next)
}

/// The account entry derived from `input`, and the credential entry a
/// reusable credential's promotion to primary rewrote (its secret moves into
/// the account entry), if one was promoted. `None` when the vault's entry
/// already says the same (nothing to write). The revision is the base's
/// plus one.
///
/// Shapes (`specs/Vault-Account-Credentials.md` § The account entry):
///
/// - an active **primary reusable credential**: the envelope carries its
///   secret (the base's, or the promoted credential's);
/// - else an active non-reusable credential: the holder-tombstone shape
///   with the compatibility holder ([`compatibility_holder`]);
/// - else (no active credential): a deletion-tombstone shape with
///   `entry.state = "active"`, which an older release applies as a removal
///   and never reseals over, listed `active, no credential` here.
///
/// A retired or removed account keeps its shape: only its identity is
/// refreshed.
pub fn derive_account_entry(
    input: DeriveInput<'_>,
    stamp: &MergeStamp,
) -> Option<(RegistryVaultPayload, Option<CredentialEntry>)> {
    let base = input.base;
    let state = base.map_or(EntryState::Active, RegistryVaultPayload::lifecycle_state);
    if state != EntryState::Active {
        // A retired or removed entry is not re-derived: its credentials
        // follow it (account state dominates).
        return None;
    }
    let live_base = base.filter(|entry| !entry.is_deletion() || entry.entry.is_some());
    let active = |credential: &&CredentialEntry| credential.entry.state == EntryState::Active;
    let primary = input
        .credentials
        .iter()
        .filter(active)
        .find(|credential| credential.secret_in.as_deref() == Some(SECRET_IN_ACCOUNT_ENTRY));
    let base_carries_secret = live_base.is_some_and(|entry| !entry.tombstone);
    let promotable = input
        .credentials
        .iter()
        .filter(active)
        .filter(|credential| !credential.is_non_reusable() && credential.secret.is_some())
        .min_by_key(|credential| {
            (
                credential.credential.minted_at,
                credential.credential.id.clone(),
            )
        });

    let shape_of = || {
        let mut shape = input.shape.clone();
        if let Some(entry) = live_base {
            // Keep what the vault records of the account itself.
            shape.aliases = entry.account.aliases.clone();
            shape.created = entry.account.created;
            shape.credential_kind = entry.account.credential_kind.or(shape.credential_kind);
            shape.browser_profile = entry.account.browser_profile.clone();
        }
        shape.status = AccountStatus::Active;
        shape
    };

    let mut promoted = None;
    let (mut next, primary_id) = match (primary, base_carries_secret, promotable) {
        (Some(primary), true, _) => (
            live_base.expect("a base that carries a secret").clone(),
            Some(primary.credential.id.clone()),
        ),
        (_, _, Some(candidate)) => {
            // Another reusable credential becomes primary, the oldest first
            // (Q89): its secret moves into the account entry.
            let mut envelope = RegistryVaultPayload::from_account(
                &shape_of(),
                candidate.secret.clone().unwrap_or(Value::Null),
                None,
            );
            envelope.account.status = AccountStatus::Active;
            let mut rewritten = candidate.clone();
            rewritten.secret = None;
            rewritten.secret_in = Some(SECRET_IN_ACCOUNT_ENTRY.to_string());
            rewritten.entry.revision += 1;
            rewritten.entry.updated_at = stamp.now;
            rewritten.entry.updated_by = stamp.device.clone();
            promoted = Some(rewritten);
            (envelope, Some(candidate.credential.id.clone()))
        }
        _ => match compatibility_holder(input.credentials) {
            Some(holder) => (RegistryVaultPayload::tombstone(&shape_of(), holder), None),
            None => {
                let at = live_base
                    .filter(|entry| entry.is_deletion())
                    .and_then(|entry| entry.deleted_at)
                    .unwrap_or(stamp.now);
                (
                    RegistryVaultPayload::deletion_tombstone(&shape_of(), at),
                    None,
                )
            }
        },
    };

    // The standing record: the vault's merged with the registry's, so a
    // record set on this device is published and one set elsewhere is
    // never rolled back (`crate::standing::merge_standing`).
    next.account.standing = None;
    next.absorb_standing(live_base.and_then(|entry| entry.account.standing.as_ref()));
    next.absorb_standing(input.shape.standing.as_ref());

    let recorded_meta = live_base.and_then(|entry| entry.entry.clone());
    let mut meta = recorded_meta.clone().unwrap_or_else(|| {
        AccountEntryMeta::first(
            &stamp.device,
            input.identity.cloned().unwrap_or_else(|| AccountIdentity::unknown("")),
            stamp.now,
        )
    });
    if let Some(identity) = input.identity {
        meta.identity = Some(identity.clone());
    }
    meta.primary_credential = primary_id;
    meta.state = EntryState::Active;
    meta.retired_at = None;
    next.entry = Some(meta);
    if let Some(entry) = live_base {
        if promoted.is_none() && super::merge::same_account_entry(entry, &next) {
            return None;
        }
    }
    let revision = base.and_then(super::merge::account_revision).unwrap_or(0) + 1;
    if let Some(meta) = next.entry.as_mut() {
        meta.revision = revision;
        meta.updated_at = stamp.now;
        meta.updated_by = stamp.device.clone();
    }
    Some((next, promoted))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kind::CredentialKind;
    use crate::test_utils::TestLog;
    use crate::types::AgentSoftware;
    use crate::vault_account::entry::tests_support::credential_entry;
    use crate::vault_account::entry::{CredentialReuse, MintedBy};
    use crate::vault_account::{HolderCustody, HolderServes, IdentitySource};
    use chrono::TimeZone as _;
    use serde_json::json;

    fn at(minute: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 10, 27, 10, minute, 0).unwrap()
    }

    fn stamp() -> MergeStamp {
        MergeStamp {
            device: "dev-b".into(),
            now: at(30),
        }
    }

    fn account() -> Account {
        let mut account = Account::new("work-a".into(), AgentSoftware::Codex);
        account.created = credential_entry().account.created;
        account.credential_kind = Some(CredentialKind::RotatingToken);
        account
    }

    fn identity() -> AccountIdentity {
        AccountIdentity {
            provider_account_sha256: "ef".repeat(32),
            source: IdentitySource::Claims,
            limit_provider: "openai-chatgpt".into(),
        }
    }

    fn held_by(device: &str, id: &str, since: u32, serves: HolderServes) -> CredentialEntry {
        let mut entry = credential_entry();
        entry.credential.id = id.into();
        let holder = entry.holder.as_mut().unwrap();
        holder.device = device.into();
        holder.since = at(since);
        holder.serves = Some(serves);
        holder.custody = Some(HolderCustody::Held);
        entry
    }

    fn reusable(id: &str, minted: u32, secret: Option<Value>, primary: bool) -> CredentialEntry {
        let mut entry = credential_entry();
        entry.credential.id = id.into();
        entry.credential.kind = CredentialReuse::Reusable;
        entry.credential.minted_at = at(minted);
        entry.credential.minted_by = MintedBy::Import;
        entry.credential.family_sha256 = String::new();
        entry.holder = None;
        entry.secret = secret;
        entry.secret_in = primary.then(|| SECRET_IN_ACCOUNT_ENTRY.to_string());
        entry
    }

    /// Account state dominates: a credential of a retired account is retired
    /// whatever its own entry says (Q88), a credential recorded under a
    /// concurrent creation of the name too, and a credential of an earlier
    /// generation is removed.
    #[test]
    fn account_state_dominates_its_credentials() {
        let _log = TestLog::new("vault_lifecycle_account_dominates");
        let credential = credential_entry();
        let live = RegistryVaultPayload::tombstone(&account(), credential.holder.clone().unwrap());
        assert_eq!(
            effective_state(Some(&live), &credential),
            EntryState::Active
        );
        assert_eq!(effective_state(None, &credential), EntryState::Active);
        let retired = account_with_state(&live, EntryState::Retired, &stamp());
        assert_eq!(
            effective_state(Some(&retired), &credential),
            EntryState::Retired
        );
        let mut concurrent = credential.clone();
        concurrent.account.created = credential.account.created + chrono::Duration::hours(1);
        assert_eq!(
            effective_state(Some(&retired), &concurrent),
            EntryState::Retired
        );
        let mut readded = live.clone();
        readded.account.created = credential.account.created + chrono::Duration::hours(2);
        assert_eq!(
            effective_state(Some(&readded), &credential),
            EntryState::Removed
        );
    }

    /// A retired account is a deletion tombstone with its state and last
    /// holder; a removed one has no holder; neither carries a secret, and a
    /// state is never lowered.
    #[test]
    fn retired_and_removed_accounts_are_deletion_tombstones() {
        let _log = TestLog::new("vault_lifecycle_account_shapes");
        let mut live = RegistryVaultPayload::from_account(
            &account(),
            json!({"OPENAI_API_KEY": "fake-key"}),
            None,
        );
        live.entry = Some(AccountEntryMeta::first("dev-a", identity(), at(1)));
        let retired = account_with_state(&live, EntryState::Retired, &stamp());
        assert!(retired.is_deletion() && retired.credential.is_null());
        assert_eq!(retired.lifecycle_state(), EntryState::Retired);
        assert_eq!(retired.entry.as_ref().unwrap().revision, 2);
        let removed = account_with_state(&retired, EntryState::Removed, &stamp());
        assert_eq!(removed.lifecycle_state(), EntryState::Removed);
        assert!(removed.holder.is_none());
        let again = account_with_state(&removed, EntryState::Retired, &stamp());
        assert_eq!(again, removed, "a state is never lowered");
    }

    /// A retired credential drops a reusable secret, keeps its holder, and
    /// advances its revision; an unchanged state writes nothing new.
    #[test]
    fn a_retired_credential_drops_its_secret_and_keeps_its_holder() {
        let _log = TestLog::new("vault_lifecycle_credential_retire");
        let shared = reusable("c-000000000001", 1, Some(json!({"key": "fake"})), false);
        let retired = credential_with_state(&shared, EntryState::Retired, &stamp());
        assert!(retired.secret.is_none() && retired.entry.state == EntryState::Retired);
        assert_eq!(retired.entry.revision, shared.entry.revision + 1);
        let held = credential_entry();
        let removed = credential_with_state(&held, EntryState::Removed, &stamp());
        assert_eq!(removed.holder, held.holder);
        assert_eq!(
            credential_with_state(&removed, EntryState::Retired, &stamp()),
            removed
        );
    }

    /// The confirmation names each other device that holds an active
    /// non-reusable credential, once.
    #[test]
    fn the_confirmation_names_the_holders_on_other_devices() {
        let _log = TestLog::new("vault_lifecycle_holders_elsewhere");
        let credentials = [
            held_by("dev-a", "c-000000000001", 1, HolderServes::Device),
            held_by("dev-a", "c-000000000002", 2, HolderServes::Device),
            held_by("dev-b", "c-000000000003", 3, HolderServes::Device),
            reusable("c-000000000004", 4, None, true),
        ];
        let holders = holders_elsewhere(&credentials, Some("dev-b"));
        assert_eq!(
            holders.iter().map(|h| h.device.as_str()).collect::<Vec<_>>(),
            vec!["dev-a"]
        );
        assert!(holders_elsewhere(&credentials[2..], Some("dev-b")).is_empty());
    }

    /// Q83 shapes: the compatibility holder (the proxy's earliest first),
    /// the primary reusable's envelope, the promotion of the oldest other
    /// reusable credential, and `active, no credential`.
    #[test]
    fn the_account_entry_is_derived_from_its_credentials() {
        let _log = TestLog::new("vault_lifecycle_derive");
        let shape = account();
        let id = identity();
        let device = held_by("dev-a", "c-0000000000a1", 1, HolderServes::Device);
        let proxy = held_by("dev-proxy", "c-0000000000a2", 5, HolderServes::LlmProxy);
        let creds = [device.clone(), proxy.clone()];
        let (held, promoted) = derive_account_entry(
            DeriveInput {
                base: None,
                shape: &shape,
                credentials: &creds,
                identity: Some(&id),
            },
            &stamp(),
        )
        .expect("a first record");
        assert!(promoted.is_none());
        assert!(held.is_holder_tombstone());
        assert_eq!(held.holder.as_ref().unwrap().device, "dev-proxy");
        assert_eq!(held.entry.as_ref().unwrap().revision, 1);
        // The same again writes nothing.
        assert!(
            derive_account_entry(
                DeriveInput {
                    base: Some(&held),
                    shape: &shape,
                    credentials: &creds,
                    identity: Some(&id),
                },
                &stamp(),
            )
            .is_none()
        );

        // Both retired: an active account with no credential.
        let retired: Vec<CredentialEntry> = creds
            .iter()
            .map(|c| credential_with_state(c, EntryState::Retired, &stamp()))
            .collect();
        let (empty, _) = derive_account_entry(
            DeriveInput {
                base: Some(&held),
                shape: &shape,
                credentials: &retired,
                identity: Some(&id),
            },
            &stamp(),
        )
        .expect("re-derived");
        assert!(empty.is_deletion() && empty.holder.is_none());
        assert_eq!(empty.lifecycle_state(), EntryState::Active);
        assert_eq!(empty.entry.as_ref().unwrap().revision, 2);

        // A primary reusable retired: the oldest other reusable one is
        // promoted, its secret moving into the account entry.
        let old = reusable("c-0000000000b1", 2, Some(json!({"key": "fake-old"})), false);
        let new = reusable("c-0000000000b2", 9, Some(json!({"key": "fake-new"})), false);
        let primary = credential_with_state(
            &reusable("c-0000000000b0", 1, None, true),
            EntryState::Retired,
            &stamp(),
        );
        let creds = [primary, new, old.clone()];
        let (envelope, promoted) = derive_account_entry(
            DeriveInput {
                base: Some(&empty),
                shape: &shape,
                credentials: &creds,
                identity: Some(&id),
            },
            &stamp(),
        )
        .expect("promoted");
        let promoted = promoted.expect("a promotion");
        assert_eq!(promoted.credential.id, old.credential.id);
        assert!(promoted.secret.is_none());
        assert_eq!(promoted.secret_in.as_deref(), Some(SECRET_IN_ACCOUNT_ENTRY));
        assert_eq!(envelope.credential, json!({"key": "fake-old"}));
        assert!(!envelope.tombstone);
        assert_eq!(
            envelope.entry.as_ref().unwrap().primary_credential.as_deref(),
            Some("c-0000000000b1")
        );
    }

    /// A retired or removed account is never re-derived into an active one.
    #[test]
    fn a_retired_account_is_not_re_derived() {
        let _log = TestLog::new("vault_lifecycle_no_rederive");
        let shape = account();
        let holder = credential_entry().holder.unwrap();
        let live = RegistryVaultPayload::tombstone(&shape, holder);
        let retired = account_with_state(&live, EntryState::Retired, &stamp());
        assert!(
            derive_account_entry(
                DeriveInput {
                    base: Some(&retired),
                    shape: &shape,
                    credentials: &[credential_entry()],
                    identity: None,
                },
                &stamp(),
            )
            .is_none()
        );
    }

    /// A removed credential's status is a tombstone at the next sequence that
    /// keeps the hashes a copy is recognized by.
    #[test]
    fn a_removed_status_keeps_its_hashes() {
        let _log = TestLog::new("vault_lifecycle_removed_status");
        let status = CredentialStatus {
            format: crate::vault_account::CREDENTIAL_STATUS_FORMAT.into(),
            account: crate::vault_account::StatusAccountRef {
                name: "work-a".into(),
                agent: AgentSoftware::Codex,
            },
            credential_id: "c-3f9a1c2b7d10".into(),
            device: "dev-a".into(),
            custody_since: at(1),
            sequence: 4,
            reported_at: at(2),
            holder_state: crate::vault_account::HolderStateReport {
                state: "ok".into(),
                since: at(1),
                reason: String::new(),
                last_refresh: None,
                access_expires_at: None,
            },
            plan: Some("plus".into()),
            limits: Vec::new(),
            recent_refresh_token_sha256: vec!["h1".into()],
        };
        let removed = removed_status(&status, at(40));
        assert_eq!(removed.sequence, 5);
        assert_eq!(removed.holder_state.state, "removed");
        assert_eq!(removed.recent_refresh_token_sha256, vec!["h1".to_string()]);
        assert!(crate::vault_account::status_supersedes(&status, &removed));
    }
}
