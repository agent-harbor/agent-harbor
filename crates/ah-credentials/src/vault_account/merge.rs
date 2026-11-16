// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Merging concurrent versions of one vault entry
//! (`specs/Vault-Account-Registry.md` § Edits from several devices, decision
//! Q71, applied per object by decision Q88 of
//! `specs/Vault-Account-Credentials.md` § Merging concurrent edits).
//!
//! Every function here is pure: given the version this device recorded and
//! the one it received, it computes the merged version, the same on every
//! device (except for `updated_at` / `updated_by`, which name the merging
//! device). The merged version gets `revision = max + 1`.
//!
//! | Field group | Merge |
//! | --- | --- |
//! | lifecycle (`state`, `retired_at`, `merged_into`) | within a generation (`account.created`) the later state of `active` < `retired` < `removed` wins; a later generation wins over an earlier one |
//! | descriptive (`aliases`) | the later `descriptive_updated_at` wins, then the lower device id |
//! | identity | set once: `claims` > `asserted` > `unknown`; two different `claims` values keep the recorded one (a mismatch the caller reports) |
//! | standing (`account.standing`) | [`crate::standing::merge_standing`]: the later `since`, on an equal `since` the non-`active` state (within a generation; a later generation keeps its own) |
//! | account entry: derived (`credential`, compatibility `holder`, `primary_credential`) | from the version with the higher revision (a tie: the received one); recomputed by the next writer |
//! | credential entry: custody (`holder`) | a successor wins (the version whose holder is the other's handover target, or whose `handover_from` is the other's holder); for one holder `held` beats `handover-pending`; else the earlier `since`, then the lower device id; a device's first claim refused by the relay yields to the claim the relay holds ([`first_claim_yields`]) |
//! | credential entry: fixed fields | from the recorded version |
//!
//! An envelope **without `entry`** is the write of an older release: it is
//! merged as if it carried the recorded revision, so it is never refused for
//! a missing revision, and it can never lower the lifecycle state.

use chrono::{DateTime, Utc};

use super::entry::{
    AccountEntryMeta, CredentialEntry, CredentialEntryMeta, CredentialStatus, EntryState,
    HolderCustody,
};
use super::identity::{AccountIdentity, IdentitySource};
use crate::types::{AccountStatus, HolderRecord};
use crate::vault_payload::RegistryVaultPayload;

/// Who merges, and when: stamped as the merged version's `updated_by` and
/// `updated_at`.
#[derive(Debug, Clone)]
pub struct MergeStamp {
    pub device: String,
    pub now: DateTime<Utc>,
}

/// The revision an envelope carries, `None` for an older release's write.
pub fn account_revision(payload: &RegistryVaultPayload) -> Option<u64> {
    payload.entry.as_ref().map(|entry| entry.revision)
}

/// Whether two `entry` objects say the same thing, ignoring the revision
/// and who wrote it when.
pub fn same_entry_meta(a: Option<&AccountEntryMeta>, b: Option<&AccountEntryMeta>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            a.state == b.state
                && a.retired_at == b.retired_at
                && a.identity == b.identity
                && a.primary_credential == b.primary_credential
                && a.merged_into == b.merged_into
                && a.descriptive_updated_at == b.descriptive_updated_at
        }
        _ => false,
    }
}

/// Whether two account entries say the same thing, ignoring the revision,
/// who wrote them when, and the derived freshness mirrors. A merge whose
/// result is the same as the received version writes nothing.
pub fn same_account_entry(a: &RegistryVaultPayload, b: &RegistryVaultPayload) -> bool {
    a.same_content(b)
        && a.account.created == b.account.created
        && a.account.aliases == b.account.aliases
        && a.deleted_at == b.deleted_at
        && a.tombstone == b.tombstone
        && a.holder.as_ref().map(HolderRecord::custody_only)
            == b.holder.as_ref().map(HolderRecord::custody_only)
}

/// Whether two credential entries say the same thing, ignoring the revision
/// and who wrote them when.
pub fn same_credential_entry(a: &CredentialEntry, b: &CredentialEntry) -> bool {
    a.account == b.account
        && a.credential == b.credential
        && a.holder.as_ref().map(HolderRecord::custody_only)
            == b.holder.as_ref().map(HolderRecord::custody_only)
        && a.secret == b.secret
        && a.secret_in == b.secret_in
        && a.entry.state == b.entry.state
        && a.entry.retired_at == b.entry.retired_at
}

/// The moment that orders two generations of one account name: a deletion
/// tombstone's removal time, else the account's creation.
fn generation_moment(payload: &RegistryVaultPayload) -> DateTime<Utc> {
    match payload.deleted_at.filter(|_| payload.is_deletion()) {
        Some(deleted_at) => deleted_at,
        None => payload.account.created,
    }
}

/// The more specific of two identities (Q82 rule 4, Q88); two different
/// claimed identities keep `recorded`.
pub fn merge_identity(
    recorded: Option<&AccountIdentity>,
    incoming: Option<&AccountIdentity>,
) -> Option<AccountIdentity> {
    match (recorded, incoming) {
        (None, None) => None,
        (Some(one), None) | (None, Some(one)) => Some(one.clone()),
        (Some(recorded), Some(incoming)) => {
            if incoming.source > recorded.source
                || (incoming.source == recorded.source
                    && recorded.source != IdentitySource::Claims
                    && recorded.provider_account_sha256.is_empty())
            {
                Some(incoming.clone())
            } else {
                Some(recorded.clone())
            }
        }
    }
}

/// Merge two versions of one account entry `acct/<name>/<agent>`:
/// `recorded` is the version this device has, `incoming` the other one.
pub fn merge_account_entries(
    recorded: &RegistryVaultPayload,
    incoming: &RegistryVaultPayload,
    stamp: &MergeStamp,
) -> RegistryVaultPayload {
    let recorded_rev = account_revision(recorded);
    let incoming_rev = account_revision(incoming);
    // An older release's write counts as the recorded revision.
    let rr = recorded_rev.or(incoming_rev).unwrap_or(0);
    let ri = incoming_rev.unwrap_or(rr);
    let next_revision = rr.max(ri) + 1;

    // An older release's sealed copy of a single-holder login (Q59-Q61:
    // only releases from before Q59 seal one) never enters an entry of this
    // model: neither its secret nor its shape replaces the entry, whatever
    // its revision or generation, so a merge never re-seals such a copy
    // for every device over a held or retired entry. The entry stands, and
    // the merged version (pushed or sealed by the caller) overwrites the
    // copy on the relay.
    // The standing record merges by its own rule (later `since`, then a
    // non-active state; `crate::standing::merge_standing`) whichever
    // version the rest of the entry is taken from.
    let standing = crate::standing::merge_standing(
        recorded.account.standing.as_ref(),
        incoming.account.standing.as_ref(),
    );
    let bumped = |kept: &RegistryVaultPayload| {
        let mut merged = kept.clone();
        merged.account.standing = standing.clone();
        if let Some(entry) = merged.entry.as_mut() {
            entry.revision = next_revision;
            entry.updated_at = stamp.now;
            entry.updated_by = stamp.device.clone();
        }
        merged
    };
    match (
        is_older_single_holder_copy(recorded),
        is_older_single_holder_copy(incoming),
    ) {
        (false, true) if recorded.entry.is_some() => return bumped(recorded),
        (true, false) if incoming.entry.is_some() => return bumped(incoming),
        _ => {}
    }

    // Two live entries of different `created`: two devices recorded the
    // name independently before either saw the other's entry. That is not
    // a new generation (a generation follows a removal, a deletion
    // tombstone), so neither side's credentials may stop being listed
    // (VAR-AREQ1): they are merged as one generation, the earlier
    // creation's, and the later creation's credential entries are listed
    // under it flagged `concurrent_creation`
    // ([`super::view`], [`crate::vault_account::VaultSnapshot::credentials_of`]).
    if recorded.account.created != incoming.account.created
        && !recorded.is_deletion()
        && !incoming.is_deletion()
    {
        let created = recorded.account.created.min(incoming.account.created);
        let mut recorded = recorded.clone();
        let mut incoming = incoming.clone();
        recorded.account.created = created;
        incoming.account.created = created;
        return merge_account_entries(&recorded, &incoming, stamp);
    }

    // Another generation of the name: the later one wins whole.
    if recorded.account.created != incoming.account.created {
        let winner = if generation_moment(incoming) > generation_moment(recorded) {
            incoming
        } else {
            recorded
        };
        let mut merged = winner.clone();
        let mut entry = winner.entry.clone().unwrap_or_else(|| meta_of_old_write(winner, stamp));
        entry.revision = next_revision;
        entry.updated_at = stamp.now;
        entry.updated_by = stamp.device.clone();
        merged.entry = Some(entry);
        return merged;
    }

    let recorded_meta =
        recorded.entry.clone().unwrap_or_else(|| meta_of_old_write(recorded, stamp));
    let incoming_meta =
        incoming.entry.clone().unwrap_or_else(|| meta_of_old_write(incoming, stamp));

    // Derived fields: from the higher revision, a tie the received one.
    let derived = if ri >= rr { incoming } else { recorded };
    let mut merged = derived.clone();

    // Lifecycle: the later state wins; on a tie the recorded version's
    // moments stand.
    let (state, lifecycle) = if incoming_meta.state > recorded_meta.state {
        (incoming_meta.state, incoming)
    } else {
        (recorded_meta.state, recorded)
    };
    let lifecycle_meta = if std::ptr::eq(lifecycle, incoming) {
        &incoming_meta
    } else {
        &recorded_meta
    };

    // Descriptive: the later edit wins, then the lower device id.
    let incoming_descriptive_wins = match (
        incoming_meta.descriptive_updated_at,
        recorded_meta.descriptive_updated_at,
    ) {
        (Some(i), Some(r)) if i != r => i > r,
        (Some(_), None) => true,
        (None, Some(_)) => false,
        _ => {
            incoming.account.aliases != recorded.account.aliases
                && !incoming_meta.updated_by.is_empty()
                && incoming_meta.updated_by < recorded_meta.updated_by
        }
    };
    let (aliases, descriptive_updated_at) = if incoming_descriptive_wins {
        (
            incoming.account.aliases.clone(),
            incoming_meta.descriptive_updated_at,
        )
    } else {
        (
            recorded.account.aliases.clone(),
            recorded_meta.descriptive_updated_at,
        )
    };
    merged.account.aliases = aliases;

    let mut entry = AccountEntryMeta {
        revision: next_revision,
        state,
        retired_at: lifecycle_meta
            .retired_at
            .or(recorded_meta.retired_at)
            .filter(|_| state >= EntryState::Retired),
        updated_at: stamp.now,
        updated_by: stamp.device.clone(),
        descriptive_updated_at,
        identity: merge_identity(
            recorded_meta.identity.as_ref(),
            incoming_meta.identity.as_ref(),
        ),
        primary_credential: derived
            .entry
            .as_ref()
            .and_then(|meta| meta.primary_credential.clone())
            .filter(|_| state == EntryState::Active),
        merged_into: lifecycle_meta.merged_into.clone().or_else(|| {
            recorded_meta.merged_into.clone().or_else(|| incoming_meta.merged_into.clone())
        }),
    };

    // An active entry keeps the derived shape (a deletion tombstone always
    // reads as removed, so an active merge never derives from one).
    if state >= EntryState::Retired {
        {
            // A retired or removed entry carries no secret, whatever the
            // derived side carried (Q73), and is written as a deletion
            // tombstone so that an older release applies a removal.
            let removed_at = lifecycle
                .deleted_at
                .or(lifecycle_meta.retired_at)
                .or(entry.retired_at)
                .unwrap_or(stamp.now);
            merged.credential = serde_json::Value::Null;
            merged.tombstone = true;
            merged.deleted_at = Some(removed_at);
            merged.expires_at = None;
            merged.last_refresh =
                Some(removed_at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true));
            merged.handover_to = None;
            if state == EntryState::Removed {
                merged.holder = None;
            } else {
                // A retired entry keeps the last holder for display.
                merged.holder = lifecycle.holder.clone().or_else(|| derived.holder.clone());
                if entry.retired_at.is_none() {
                    entry.retired_at = Some(removed_at);
                }
            }
            entry.primary_credential = None;
        }
    }
    merged.account.status = AccountStatus::Active;
    merged.account.standing = standing;
    merged.holder = merged.holder.as_ref().map(HolderRecord::custody_only);
    merged.entry = Some(entry);
    merged
}

/// Whether `payload` is an older release's live sealed copy of a
/// single-holder (rotating) login: no `entry`, not a tombstone, and a
/// credential only one device may hold.
fn is_older_single_holder_copy(payload: &RegistryVaultPayload) -> bool {
    payload.entry.is_none() && !payload.tombstone && payload.is_rotating()
}

/// The `entry` an older release's write stands for: its lifecycle shape and
/// nothing else.
fn meta_of_old_write(payload: &RegistryVaultPayload, stamp: &MergeStamp) -> AccountEntryMeta {
    AccountEntryMeta {
        revision: 0,
        state: payload.lifecycle_state(),
        retired_at: None,
        updated_at: stamp.now,
        updated_by: String::new(),
        descriptive_updated_at: None,
        identity: None,
        primary_credential: None,
        merged_into: None,
    }
}

/// Which of two holder records of one credential keeps custody (Q71's
/// custody rule).
pub fn custody_winner<'a>(
    recorded: Option<&'a HolderRecord>,
    incoming: Option<&'a HolderRecord>,
) -> Option<&'a HolderRecord> {
    let (recorded, incoming) = match (recorded, incoming) {
        (None, None) => return None,
        (Some(one), None) | (None, Some(one)) => return Some(one),
        (Some(recorded), Some(incoming)) => (recorded, incoming),
    };
    // A successor: the holder the other handed over to.
    if incoming.device != recorded.device
        && incoming.handover_from.as_deref() == Some(recorded.device.as_str())
    {
        return Some(incoming);
    }
    if recorded.device != incoming.device
        && recorded.handover_from.as_deref() == Some(incoming.device.as_str())
    {
        return Some(recorded);
    }
    let held = |holder: &HolderRecord| {
        holder.custody.unwrap_or(HolderCustody::Held) == HolderCustody::Held
    };
    if recorded.device == incoming.device {
        return Some(match (held(recorded), held(incoming)) {
            (false, true) => incoming,
            _ => recorded,
        });
    }
    // Two independent claims: the earlier keeps it, then the lower device id.
    Some(
        if (incoming.since, incoming.device.as_str()) < (recorded.since, recorded.device.as_str()) {
            incoming
        } else {
            recorded
        },
    )
}

/// Merge two versions of one credential entry `cred/<name>/<agent>/<id>`.
pub fn merge_credential_entries(
    recorded: &CredentialEntry,
    incoming: &CredentialEntry,
    stamp: &MergeStamp,
) -> CredentialEntry {
    let next_revision = recorded.entry.revision.max(incoming.entry.revision) + 1;
    if recorded.account.created != incoming.account.created {
        let mut merged = if incoming.account.created > recorded.account.created {
            incoming.clone()
        } else {
            recorded.clone()
        };
        merged.entry.revision = next_revision;
        merged.entry.updated_at = stamp.now;
        merged.entry.updated_by = stamp.device.clone();
        return merged;
    }
    let derived = if incoming.entry.revision >= recorded.entry.revision {
        incoming
    } else {
        recorded
    };
    let (state, lifecycle) = if incoming.entry.state > recorded.entry.state {
        (incoming.entry.state, incoming)
    } else {
        (recorded.entry.state, recorded)
    };
    let holder = custody_winner(recorded.holder.as_ref(), incoming.holder.as_ref())
        .map(HolderRecord::custody_only);
    // Fixed when recorded: nobody changes them, except the holder's
    // re-authentication of the credential (Q85, "Re-authentication"): same id
    // and label, a new token family recorded with a later `minted_at` by the
    // same holder; that version's family, `minted_at` and identity stand.
    let refamily = |from: &CredentialEntry, to: &CredentialEntry| {
        from.credential.id == to.credential.id
            && from.credential.minted_at > to.credential.minted_at
            && !from.credential.family_sha256.is_empty()
            && from.holder.as_ref().map(|holder| &holder.device)
                == to.holder.as_ref().map(|holder| &holder.device)
    };
    let mut credential = recorded.credential.clone();
    for (from, to) in [(incoming, recorded), (recorded, incoming)] {
        if refamily(from, to) {
            credential.family_sha256 = from.credential.family_sha256.clone();
            credential.minted_at = from.credential.minted_at;
            credential.provider_account_sha256 = from.credential.provider_account_sha256.clone();
        }
    }
    CredentialEntry {
        format: recorded.format.clone(),
        account: recorded.account.clone(),
        credential,
        holder,
        secret: if state == EntryState::Active {
            derived.secret.clone()
        } else {
            None
        },
        secret_in: if state == EntryState::Active {
            derived.secret_in.clone()
        } else {
            None
        },
        entry: CredentialEntryMeta {
            revision: next_revision,
            state,
            retired_at: lifecycle
                .entry
                .retired_at
                .or(recorded.entry.retired_at)
                .filter(|_| state >= EntryState::Retired),
            updated_at: stamp.now,
            updated_by: stamp.device.clone(),
        },
    }
}

/// Whether `incoming`, this device's (`device`) first write of a claim of a
/// login that exists before this design (`minted_by` `migration` or
/// `adoption`, the id derived from the token family), yields to `recorded`,
/// the version the relay already holds when it refused the claim with
/// `409` (decision Q69's compare-and-set).
///
/// Two devices claiming one family write one object, so the relay orders
/// them: the claim that reached it first is the earlier claim of Q71. The
/// custody rule of [`custody_winner`] compares `since`, which two devices
/// stamp with their own clocks; applied here, a later claimer whose clock
/// runs behind would take custody from a device that the relay already
/// confirmed as holder and that may have refreshed the login since (its
/// refresh spends the other's token). The custody rule stays for every
/// other conflict: a handover's successor, two versions of one holder's
/// custody, and a re-assertion of custody recorded earlier (its `since` is
/// the recorded one, and its write is not a first revision of a claim).
pub fn first_claim_yields(
    recorded: &CredentialEntry,
    incoming: &CredentialEntry,
    device: &str,
) -> bool {
    let first_claim = incoming.entry.revision <= 1
        && incoming.entry.state == EntryState::Active
        && matches!(
            incoming.credential.minted_by,
            super::entry::MintedBy::Migration | super::entry::MintedBy::Adoption
        )
        && incoming.credential.minted_on == device
        && incoming.holder.as_ref().is_some_and(|holder| holder.device == device);
    let held_elsewhere = recorded.account.created == incoming.account.created
        && recorded.holder.as_ref().is_some_and(|holder| {
            holder.device != device && holder.handover_from.as_deref() != Some(device)
        });
    first_claim && held_elsewhere
}

/// Which of two versions of one status object a reader keeps: of one
/// custody, the higher `sequence` (it never goes back); of two custodies,
/// the later report. `true` when `incoming` is to be installed.
pub fn status_supersedes(recorded: &CredentialStatus, incoming: &CredentialStatus) -> bool {
    if recorded.device == incoming.device && recorded.custody_since == incoming.custody_since {
        incoming.sequence > recorded.sequence
            || (incoming.sequence == recorded.sequence
                && incoming.reported_at > recorded.reported_at)
    } else {
        incoming.reported_at > recorded.reported_at
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils::TestLog;
    use crate::types::{Account, AgentSoftware};
    use crate::vault_account::entry::{
        ACCOUNT_CREDENTIAL_FORMAT, CredentialAccountRef, CredentialInfo, CredentialReuse, MintedBy,
    };
    use crate::vault_account::{HolderServes, IdentitySource};
    use chrono::TimeZone as _;

    fn at(minute: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 10, 26, 10, minute, 0).unwrap()
    }

    fn stamp(device: &str) -> MergeStamp {
        MergeStamp {
            device: device.into(),
            now: at(59),
        }
    }

    fn account() -> Account {
        let mut account = Account::new("work-a".into(), AgentSoftware::Codex);
        account.created = at(0);
        account
    }

    fn holder(device: &str, since: u32) -> HolderRecord {
        let mut holder = HolderRecord::new(device, "ab".repeat(32));
        holder.since = at(since);
        holder.serves = Some(HolderServes::LlmProxy);
        holder.custody = Some(HolderCustody::Held);
        holder
    }

    fn held_entry(revision: u64, device: &str) -> RegistryVaultPayload {
        let mut payload = RegistryVaultPayload::tombstone(&account(), holder("dev-custodian", 1));
        payload.entry = Some(AccountEntryMeta {
            revision,
            state: EntryState::Active,
            retired_at: None,
            updated_at: at(2),
            updated_by: device.into(),
            descriptive_updated_at: None,
            identity: Some(AccountIdentity {
                provider_account_sha256: "11".repeat(32),
                source: IdentitySource::Claims,
                limit_provider: "openai-chatgpt".into(),
            }),
            primary_credential: None,
            merged_into: None,
        });
        payload
    }

    /// A retire on one device and an alias edit on another, made from the
    /// same version, both survive (Verification 3 of the registry).
    #[test]
    fn a_retire_and_a_concurrent_alias_edit_both_survive() {
        let log = TestLog::new("vault_merge_retire_and_alias");
        let base = held_entry(7, "dev-custodian");
        let mut retired = base.clone();
        {
            let meta = retired.entry.as_mut().unwrap();
            meta.revision = 8;
            meta.state = EntryState::Retired;
            meta.retired_at = Some(at(30));
            meta.updated_by = "dev-a".into();
        }
        let mut aliased = base.clone();
        aliased.account.aliases = vec!["team-alias".into()];
        {
            let meta = aliased.entry.as_mut().unwrap();
            meta.revision = 8;
            meta.descriptive_updated_at = Some(at(31));
            meta.updated_by = "dev-b".into();
        }
        for (recorded, incoming) in [(&retired, &aliased), (&aliased, &retired)] {
            let merged = merge_account_entries(recorded, incoming, &stamp("dev-c"));
            let meta = merged.entry.as_ref().unwrap();
            log.append(format!("state={:?} rev={}", meta.state, meta.revision));
            assert_eq!(meta.state, EntryState::Retired, "the retire survives");
            assert_eq!(meta.retired_at, Some(at(30)));
            assert_eq!(
                merged.account.aliases,
                vec!["team-alias".to_string()],
                "the alias survives"
            );
            assert_eq!(meta.revision, 9, "max + 1");
            // A retired entry is a deletion tombstone for older releases,
            // with no secret, keeping the last holder for display.
            assert!(merged.is_deletion());
            assert!(merged.credential.is_null());
            assert_eq!(merged.holder.as_ref().unwrap().device, "dev-custodian");
        }
    }

    #[test]
    fn the_lifecycle_never_goes_back_within_a_generation() {
        let _log = TestLog::new("vault_merge_lifecycle_order");
        let active = held_entry(12, "dev-a");
        let mut removed = held_entry(3, "dev-b");
        removed.entry.as_mut().unwrap().state = EntryState::Removed;
        removed.deleted_at = Some(at(20));
        removed.tombstone = true;
        let merged = merge_account_entries(&active, &removed, &stamp("dev-a"));
        assert_eq!(merged.lifecycle_state(), EntryState::Removed);
        assert_eq!(merged.entry.as_ref().unwrap().revision, 13);
        assert!(merged.holder.is_none(), "a removed entry names no holder");
    }

    #[test]
    fn a_later_generation_wins_over_an_earlier_removal() {
        let _log = TestLog::new("vault_merge_generations");
        let mut removed = held_entry(5, "dev-a");
        removed.entry.as_mut().unwrap().state = EntryState::Removed;
        removed.tombstone = true;
        removed.deleted_at = Some(at(10));
        removed.holder = None;
        let mut readded = held_entry(1, "dev-b");
        readded.account.created = at(15);
        let merged = merge_account_entries(&removed, &readded, &stamp("dev-c"));
        assert_eq!(merged.account.created, at(15));
        assert_eq!(merged.lifecycle_state(), EntryState::Active);
        assert_eq!(
            merged.entry.as_ref().unwrap().revision,
            6,
            "continues from the removal"
        );

        // A copy created before the removal does not bring the account back.
        let mut stale = held_entry(9, "dev-b");
        stale.account.created = at(0) - chrono::Duration::days(1);
        let merged = merge_account_entries(&removed, &stale, &stamp("dev-c"));
        assert_eq!(merged.lifecycle_state(), EntryState::Removed);
    }

    /// An older release's write carries no revision: it is merged as if it
    /// had the recorded one, and cannot lower the lifecycle.
    #[test]
    fn an_older_release_write_is_merged_and_never_lowers_the_lifecycle() {
        let _log = TestLog::new("vault_merge_old_release_write");
        let mut retired = held_entry(4, "dev-a");
        retired.entry.as_mut().unwrap().state = EntryState::Retired;
        retired.entry.as_mut().unwrap().retired_at = Some(at(5));
        // An older release's holder tombstone of the same account.
        let old = RegistryVaultPayload::tombstone(&account(), holder("dev-custodian", 1));
        assert!(old.entry.is_none());
        let merged = merge_account_entries(&retired, &old, &stamp("dev-a"));
        let meta = merged.entry.as_ref().unwrap();
        assert_eq!(meta.state, EntryState::Retired);
        assert_eq!(meta.revision, 5, "the recorded revision plus one");
        assert_eq!(
            meta.identity.as_ref().unwrap().source,
            IdentitySource::Claims,
            "identity kept"
        );

        // An older release's removal removes.
        let removal = RegistryVaultPayload::deletion_tombstone(&account(), at(40));
        let merged = merge_account_entries(&held_entry(4, "dev-a"), &removal, &stamp("dev-a"));
        assert_eq!(merged.lifecycle_state(), EntryState::Removed);
        assert_eq!(merged.deleted_at, Some(at(40)));

        // Its custody change (a holder tombstone of another device) is the
        // derived field of the higher (here: equal) revision: it is taken.
        let moved = RegistryVaultPayload::tombstone(&account(), holder("dev-new", 30));
        let merged = merge_account_entries(&held_entry(4, "dev-a"), &moved, &stamp("dev-a"));
        assert_eq!(merged.holder.as_ref().unwrap().device, "dev-new");
        assert_eq!(merged.entry.as_ref().unwrap().revision, 5);
    }

    /// Regression: an older release's sealed copy of a rotating login (what
    /// a release from before Q59 pushes) merged with a held or retired
    /// entry, in either direction and whatever its generation, never brings
    /// its secret into the merged version: the entry stands, with its
    /// revision advanced, so the merge that is pushed or re-sealed carries
    /// no refresh token.
    #[test]
    fn an_older_release_sealed_copy_never_resurrects_over_an_entry() {
        let log = TestLog::new("vault_merge_old_sealed_copy");
        let copy = |created: DateTime<Utc>| {
            let mut account = account();
            account.created = created;
            account.credential_kind = Some(crate::kind::CredentialKind::RotatingToken);
            RegistryVaultPayload::from_account(
                &account,
                serde_json::json!({"tokens": {"refresh_token": "fake-refresh-old-copy"}}),
                None,
            )
        };
        let mut retired = held_entry(4, "dev-a");
        retired.entry.as_mut().unwrap().state = EntryState::Retired;
        for (what, entry) in [("held", held_entry(4, "dev-a")), ("retired", retired)] {
            for created in [at(0), at(30), at(0) - chrono::Duration::days(1)] {
                let old = copy(created);
                assert!(old.is_rotating() && old.entry.is_none());
                for merged in [
                    merge_account_entries(&entry, &old, &stamp("dev-b")),
                    merge_account_entries(&old, &entry, &stamp("dev-b")),
                ] {
                    let bytes = merged.to_bytes().unwrap();
                    log.append(format!(
                        "{what} {created}: {}",
                        String::from_utf8_lossy(&bytes)
                    ));
                    assert!(
                        !String::from_utf8_lossy(&bytes).contains("fake-refresh-old-copy"),
                        "{what}: the copy's secret never enters the merge"
                    );
                    assert!(merged.tombstone && merged.credential.is_null(), "{what}");
                    assert_eq!(merged.account.created, entry.account.created, "{what}");
                    assert_eq!(
                        merged.lifecycle_state(),
                        entry.lifecycle_state(),
                        "{what}: the entry's lifecycle stands"
                    );
                    assert_eq!(merged.entry.as_ref().unwrap().revision, 5, "{what}");
                }
            }
        }
    }

    /// Regression (VAR-AREQ1): two devices that record one name
    /// independently, before either sees the other's entry, are one
    /// generation, the earlier creation's; neither creation replaces the
    /// other, so the credentials of both stay listed.
    #[test]
    fn two_independent_creations_of_one_name_are_one_generation() {
        let _log = TestLog::new("vault_merge_concurrent_creations");
        let first = held_entry(1, "dev-a");
        let mut second = held_entry(1, "dev-b");
        second.account.created = at(30);
        second.holder = Some(holder("dev-b", 31));
        for merged in [
            merge_account_entries(&first, &second, &stamp("dev-a")),
            merge_account_entries(&second, &first, &stamp("dev-b")),
        ] {
            assert_eq!(merged.account.created, at(0), "the earlier creation");
            assert_eq!(merged.lifecycle_state(), EntryState::Active);
            assert_eq!(merged.entry.as_ref().unwrap().revision, 2);
        }
        // A removal followed by a re-add is still a new generation.
        let removal = RegistryVaultPayload::deletion_tombstone(&account(), at(20));
        let merged = merge_account_entries(&removal, &second, &stamp("dev-c"));
        assert_eq!(merged.account.created, at(30));
        assert_eq!(merged.lifecycle_state(), EntryState::Active);
    }

    #[test]
    fn identity_is_set_once_and_the_more_specific_source_wins() {
        let _log = TestLog::new("vault_merge_identity");
        let claims = AccountIdentity {
            provider_account_sha256: "aa".repeat(32),
            source: IdentitySource::Claims,
            limit_provider: "xai".into(),
        };
        let other_claims = AccountIdentity {
            provider_account_sha256: "bb".repeat(32),
            ..claims.clone()
        };
        let asserted = AccountIdentity {
            provider_account_sha256: "cc".repeat(32),
            source: IdentitySource::Asserted,
            limit_provider: "xai".into(),
        };
        let unknown = AccountIdentity::unknown("xai");
        assert_eq!(
            merge_identity(Some(&unknown), Some(&asserted)),
            Some(asserted.clone())
        );
        assert_eq!(
            merge_identity(Some(&asserted), Some(&claims)),
            Some(claims.clone())
        );
        assert_eq!(
            merge_identity(Some(&claims), Some(&unknown)),
            Some(claims.clone())
        );
        // Two different claimed identities: the recorded one stays.
        assert_eq!(
            merge_identity(Some(&claims), Some(&other_claims)),
            Some(claims.clone())
        );
    }

    #[test]
    fn same_content_merges_write_nothing_new() {
        let _log = TestLog::new("vault_merge_idempotent");
        let a = held_entry(3, "dev-a");
        let mut b = a.clone();
        b.entry.as_mut().unwrap().revision = 4;
        b.entry.as_mut().unwrap().updated_by = "dev-b".into();
        assert!(
            same_account_entry(&a, &b),
            "revision and writer are not content"
        );
        let merged = merge_account_entries(&a, &b, &stamp("dev-c"));
        assert!(same_account_entry(&merged, &b));
    }

    fn credential(revision: u64, holder: HolderRecord) -> CredentialEntry {
        CredentialEntry {
            format: ACCOUNT_CREDENTIAL_FORMAT.into(),
            account: CredentialAccountRef {
                name: "work-a".into(),
                agent: AgentSoftware::Codex,
                created: at(0),
            },
            credential: CredentialInfo {
                id: "c-0123456789ab".into(),
                label: "proxy-host".into(),
                kind: CredentialReuse::NonReusable,
                credential_kind: None,
                minted_at: at(1),
                minted_on: "dev-custodian".into(),
                minted_by: MintedBy::Migration,
                family_sha256: "dd".repeat(32),
                provider_account_sha256: String::new(),
            },
            holder: Some(holder),
            secret: None,
            secret_in: None,
            entry: CredentialEntryMeta {
                revision,
                state: EntryState::Active,
                retired_at: None,
                updated_at: at(2),
                updated_by: "dev-custodian".into(),
            },
        }
    }

    #[test]
    fn custody_conflicts_keep_the_successor_or_the_earlier_claim() {
        let _log = TestLog::new("vault_merge_custody");
        // A handover from the custodian to dev-new is the successor.
        let mut taken = holder("dev-new", 30);
        taken.handover_from = Some("dev-custodian".into());
        let old = credential(4, holder("dev-custodian", 1));
        let new = credential(5, taken.clone());
        for (recorded, incoming) in [(&old, &new), (&new, &old)] {
            let merged = merge_credential_entries(recorded, incoming, &stamp("dev-x"));
            assert_eq!(merged.holder.as_ref().unwrap().device, "dev-new");
            assert_eq!(merged.entry.revision, 6);
        }
        // For one holder, `held` beats `handover-pending`.
        let mut pending = taken.clone();
        pending.custody = Some(HolderCustody::HandoverPending);
        let merged = merge_credential_entries(
            &credential(5, pending),
            &credential(5, taken.clone()),
            &stamp("dev-x"),
        );
        assert_eq!(merged.holder.unwrap().custody, Some(HolderCustody::Held));
        // Two independent claims: the earlier `since` keeps it.
        let merged = merge_credential_entries(
            &credential(2, holder("dev-late", 40)),
            &credential(2, holder("dev-early", 10)),
            &stamp("dev-x"),
        );
        assert_eq!(merged.holder.unwrap().device, "dev-early");
        // Fixed fields never change; the lifecycle only advances.
        let mut retired = credential(1, holder("dev-custodian", 1));
        retired.entry.state = EntryState::Retired;
        retired.credential.label = "changed".into();
        let merged = merge_credential_entries(&old, &retired, &stamp("dev-x"));
        assert_eq!(merged.entry.state, EntryState::Retired);
        assert_eq!(merged.credential.label, "proxy-host");
    }

    /// Q85, "Re-authentication": the holder's re-authentication of its
    /// credential (a later `minted_at`, a new family, the same holder) is kept
    /// whichever side of the merge it is on; another device's version never
    /// replaces the family, and a refresh (no new `minted_at`) changes nothing.
    #[test]
    fn the_holders_re_authentication_records_the_new_family() {
        let _log = TestLog::new("vault_merge_reauth_family");
        let recorded = credential(3, holder("dev-custodian", 1));
        let mut reauth = recorded.clone();
        reauth.credential.family_sha256 = "ee".repeat(32);
        reauth.credential.minted_at = at(30);
        reauth.credential.provider_account_sha256 = "11".repeat(32);
        for (a, b) in [(&recorded, &reauth), (&reauth, &recorded)] {
            let merged = merge_credential_entries(a, b, &stamp("dev-x"));
            assert_eq!(merged.credential.family_sha256, "ee".repeat(32));
            assert_eq!(merged.credential.minted_at, at(30));
            assert_eq!(merged.credential.provider_account_sha256, "11".repeat(32));
            assert_eq!(merged.credential.label, "proxy-host");
        }
        let mut elsewhere = reauth.clone();
        elsewhere.holder = Some(holder("dev-other", 40));
        let merged = merge_credential_entries(&recorded, &elsewhere, &stamp("dev-x"));
        assert_eq!(merged.credential.family_sha256, "dd".repeat(32));
        let mut refreshed = recorded.clone();
        refreshed.credential.family_sha256 = "ff".repeat(32);
        let merged = merge_credential_entries(&recorded, &refreshed, &stamp("dev-x"));
        assert_eq!(merged.credential.family_sha256, "dd".repeat(32));
    }

    /// Q69: two devices' first claims of one family are ordered by the
    /// relay, never by their clocks. B's claim, refused with `409` against
    /// A's, yields even when B's clock stamped an earlier `since`; the
    /// custody rule still decides every other conflict.
    #[test]
    fn a_first_claim_refused_by_the_relay_yields_whatever_the_clocks_say() {
        let _log = TestLog::new("vault_merge_first_claim_yields");
        let claim = |device: &str, since: u32| {
            let mut entry = credential(1, holder(device, since));
            entry.credential.minted_on = device.into();
            entry.credential.minted_at = at(since);
            entry
        };
        // A's claim reached the relay first; B's clock runs ten minutes
        // behind, so its claim carries the earlier `since`.
        let on_relay = claim("dev-a", 20);
        let b_claim = claim("dev-b", 10);
        assert!(first_claim_yields(&on_relay, &b_claim, "dev-b"));
        // The custody rule alone would have handed it to B.
        let by_clock = merge_credential_entries(&on_relay, &b_claim, &stamp("dev-b"));
        assert_eq!(by_clock.holder.unwrap().device, "dev-b");
        // An adoption's first claim yields too.
        let mut adopted = claim("dev-b", 10);
        adopted.credential.minted_by = MintedBy::Adoption;
        assert!(first_claim_yields(&on_relay, &adopted, "dev-b"));

        // Not a first claim of this device: the custody rule decides.
        // A later revision (a re-assertion of recorded custody).
        let mut reasserted = claim("dev-b", 10);
        reasserted.entry.revision = 3;
        assert!(!first_claim_yields(&on_relay, &reasserted, "dev-b"));
        // A sign-in's credential (a random id, never contested).
        let mut signed_in = claim("dev-b", 10);
        signed_in.credential.minted_by = MintedBy::SignIn;
        assert!(!first_claim_yields(&on_relay, &signed_in, "dev-b"));
        // Another device's write merged here.
        assert!(!first_claim_yields(&on_relay, &b_claim, "dev-c"));
        // The relay's version is this device's own custody, or a handover
        // from this device: not another device's claim.
        assert!(!first_claim_yields(&claim("dev-b", 5), &b_claim, "dev-b"));
        let mut successor = claim("dev-a", 20);
        successor.holder.as_mut().unwrap().handover_from = Some("dev-b".into());
        assert!(!first_claim_yields(&successor, &b_claim, "dev-b"));
        // A retired claim of this device is a lifecycle write, not a claim.
        let mut retired = claim("dev-b", 10);
        retired.entry.state = EntryState::Retired;
        assert!(!first_claim_yields(&on_relay, &retired, "dev-b"));
        // Another generation of the account: the generation rule decides.
        let mut other_generation = claim("dev-b", 10);
        other_generation.account.created = at(3);
        assert!(!first_claim_yields(&on_relay, &other_generation, "dev-b"));
    }
}
