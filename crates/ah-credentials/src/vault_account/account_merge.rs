// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah credentials merge <ACCOUNT> --into <ACCOUNT>`: the operator's merge
//! of two accounts found to share one identity
//! (`specs/Vault-Account-Credentials.md` § Account identity, rule 5 of
//! decision Q82; `specs/Vault-Account-Credentials-Operations.md` § CLI
//! presentation, Q90).
//!
//! Nothing is ever merged automatically: a merge pools two accounts'
//! limits, caps and selection. The merge is refused when both identities
//! come from claims and differ, and needs the operator's assertion when
//! either is not from claims ([`merge_requirements`]).
//!
//! [`plan_merge`] computes the writes, in the order the spec gives:
//!
//! 1. each credential entry of the absorbed account re-recorded under the
//!    target, with its id, its label (suffixed on a collision) and its
//!    holder; a reusable primary secret of the absorbed account becomes a
//!    non-primary reusable credential of the target;
//! 2. the target's entry with the absorbed name added to its aliases (and
//!    its derived fields recomputed);
//! 3. the absorbed entry as a deletion tombstone with `merged_into`.
//!
//! Each write is idempotent, so a merge interrupted at any point is
//! completed by running it again: an absorbed entry already merged into the
//! target is accepted, credentials already re-recorded are kept as they are.

use super::entry::{
    CredentialAccountRef, CredentialEntry, CredentialEntryMeta, EntryState, SECRET_IN_ACCOUNT_ENTRY,
};
use super::identity::{AccountIdentity, IdentitySource};
use super::lifecycle::{DeriveInput, account_with_state, derive_account_entry};
use super::merge::{MergeStamp, merge_identity};
use crate::types::Account;
use crate::vault_payload::RegistryVaultPayload;

/// Why a merge is refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeRefusal {
    /// The two selectors name one account.
    SameAccount,
    /// The accounts are of different agents.
    DifferentAgents,
    /// An account is retired or removed (and not already merged into the
    /// target); the name of the account.
    NotActive(String),
    /// The absorbed account was merged into another account; that one.
    MergedElsewhere(String),
    /// Both identities come from claims and differ.
    AccountIdentityMismatch,
}

impl MergeRefusal {
    /// The stable code.
    pub fn code(&self) -> &'static str {
        match self {
            Self::SameAccount => "merge_same_account",
            Self::DifferentAgents => "merge_different_agents",
            Self::NotActive(_) => "account_not_active",
            Self::MergedElsewhere(_) => "account_merged_elsewhere",
            Self::AccountIdentityMismatch => super::attach::ACCOUNT_IDENTITY_MISMATCH,
        }
    }

    /// What it means, for the operator.
    pub fn message(&self) -> String {
        match self {
            Self::SameAccount => "an account cannot be merged into itself".to_string(),
            Self::DifferentAgents => {
                "the two accounts belong to different agents; only accounts of one agent can be \
                 one account"
                    .to_string()
            }
            Self::NotActive(name) => {
                format!("account '{name}' is retired or removed; only active accounts are merged")
            }
            Self::MergedElsewhere(other) => {
                format!("the account was already merged into '{other}'")
            }
            Self::AccountIdentityMismatch => {
                "the two accounts' credentials name different provider accounts, so they are not \
                 one account; nothing was changed"
                    .to_string()
            }
        }
    }
}

/// The two accounts of a merge, as the vault records them.
#[derive(Debug, Clone, Copy)]
pub struct MergeSides<'a> {
    /// The account that is absorbed (its name becomes an alias).
    pub absorbed: &'a RegistryVaultPayload,
    /// Its credential entries (of its generation).
    pub absorbed_credentials: &'a [CredentialEntry],
    /// The account it is merged into.
    pub target: &'a RegistryVaultPayload,
    /// Its credential entries.
    pub target_credentials: &'a [CredentialEntry],
}

fn identity_of(payload: &RegistryVaultPayload) -> Option<&AccountIdentity> {
    payload.entry.as_ref().and_then(|meta| meta.identity.as_ref())
}

fn merged_into(payload: &RegistryVaultPayload) -> Option<&str> {
    payload.entry.as_ref().and_then(|meta| meta.merged_into.as_deref())
}

/// Whether the absorbed account is already merged into the target (a merge
/// interrupted after its last write, or run twice).
pub fn already_merged(sides: MergeSides<'_>) -> bool {
    merged_into(sides.absorbed) == Some(sides.target.account.name.as_str())
}

/// Whether the merge needs the operator's assertion (Q82 rule 3: either
/// identity is not from claims), or why it is refused.
pub fn merge_requirements(sides: MergeSides<'_>) -> Result<bool, MergeRefusal> {
    let (absorbed, target) = (sides.absorbed, sides.target);
    if absorbed.account.agent != target.account.agent {
        return Err(MergeRefusal::DifferentAgents);
    }
    if absorbed.account.name == target.account.name {
        return Err(MergeRefusal::SameAccount);
    }
    if target.lifecycle_state() != EntryState::Active {
        return Err(MergeRefusal::NotActive(target.account.name.clone()));
    }
    if let Some(other) = merged_into(absorbed) {
        if other != target.account.name {
            return Err(MergeRefusal::MergedElsewhere(other.to_string()));
        }
        // Resuming: the operator already decided.
        return Ok(false);
    }
    if absorbed.lifecycle_state() != EntryState::Active {
        return Err(MergeRefusal::NotActive(absorbed.account.name.clone()));
    }
    let claimed = |identity: Option<&AccountIdentity>| {
        identity
            .filter(|identity| {
                identity.source == IdentitySource::Claims
                    && !identity.provider_account_sha256.is_empty()
            })
            .cloned()
    };
    match (claimed(identity_of(absorbed)), claimed(identity_of(target))) {
        (Some(a), Some(t)) if a.provider_account_sha256 != t.provider_account_sha256 => {
            Err(MergeRefusal::AccountIdentityMismatch)
        }
        (Some(_), Some(_)) => Ok(false),
        _ => Ok(true),
    }
}

/// The writes of a merge (see the module documentation), each `None` or
/// absent when the vault already has it.
#[derive(Debug, Clone, Default)]
pub struct MergePlan {
    /// Credential entries to seal under the target, in order.
    pub credentials: Vec<CredentialEntry>,
    /// The target's entry, when it changes.
    pub target: Option<RegistryVaultPayload>,
    /// The absorbed entry's tombstone, when it is not written yet.
    pub absorbed: Option<RegistryVaultPayload>,
}

/// A label unique among `taken`: `wanted`, else `wanted-2`, `wanted-3`, ...
pub fn unique_label(wanted: &str, taken: &[&str]) -> String {
    if !taken.contains(&wanted) {
        return wanted.to_string();
    }
    (2..)
        .map(|n| format!("{wanted}-{n}"))
        .find(|candidate| !taken.contains(&candidate.as_str()))
        .expect("an unbounded range finds a free label")
}

/// Plan the merge of `sides` (already checked by [`merge_requirements`]).
/// `shape` is the target's registry view, for a derived entry's shape.
pub fn plan_merge(sides: MergeSides<'_>, shape: &Account, stamp: &MergeStamp) -> MergePlan {
    let (absorbed, target) = (sides.absorbed, sides.target);
    let mut plan = MergePlan::default();
    let mut all: Vec<CredentialEntry> = sides.target_credentials.to_vec();
    let absorbed_primary = absorbed.entry.as_ref().and_then(|meta| meta.primary_credential.clone());

    // 1. Each credential of the absorbed account, re-recorded under the target.
    for credential in sides.absorbed_credentials {
        if all.iter().any(|known| known.credential.id == credential.credential.id) {
            continue;
        }
        // A credential of an account merged away is not removed by the merge
        // itself (the absorbed entry's tombstone): its own state counts, and
        // a credential removed before the merge stays behind.
        if credential.entry.state == EntryState::Removed {
            continue;
        }
        let taken: Vec<&str> = all.iter().map(|known| known.credential.label.as_str()).collect();
        let mut moved = credential.clone();
        moved.account = CredentialAccountRef {
            name: target.account.name.clone(),
            agent: target.account.agent,
            created: target.account.created,
        };
        moved.credential.label = unique_label(&credential.credential.label, &taken);
        // The absorbed account's primary reusable secret becomes a
        // non-primary reusable credential of the target.
        if moved.secret_in.as_deref() == Some(SECRET_IN_ACCOUNT_ENTRY)
            || absorbed_primary.as_deref() == Some(credential.credential.id.as_str())
        {
            moved.secret_in = None;
            // Only a reusable credential carries a secret sealed for every
            // device; a single-holder login's secret never enters one, even
            // from an older release's sealed copy left in the entry (Q59).
            moved.secret = (!credential.is_non_reusable()
                && !absorbed.tombstone
                && !absorbed.credential.is_null())
            .then(|| absorbed.credential.clone());
        }
        moved.entry = CredentialEntryMeta {
            revision: 1,
            state: credential.entry.state,
            retired_at: credential.entry.retired_at,
            updated_at: stamp.now,
            updated_by: stamp.device.clone(),
        };
        plan.credentials.push(moved.clone());
        all.push(moved);
    }

    // 2. The target's entry, with the absorbed name as an alias.
    let mut with_alias = target.clone();
    if !with_alias.account.aliases.contains(&absorbed.account.name) {
        with_alias.account.aliases.push(absorbed.account.name.clone());
        with_alias.account.aliases.sort();
        with_alias.account.aliases.dedup();
        if let Some(meta) = with_alias.entry.as_mut() {
            meta.descriptive_updated_at = Some(stamp.now);
        }
    }
    let identity = merge_identity(identity_of(target), identity_of(absorbed));
    if let Some(meta) = with_alias.entry.as_mut() {
        meta.identity = identity.clone();
    }
    let mut shape = shape.clone();
    shape.aliases = with_alias.account.aliases.clone();
    let derived = derive_account_entry(
        DeriveInput {
            base: Some(&with_alias),
            shape: &shape,
            credentials: &all,
            identity: identity.as_ref(),
        },
        stamp,
    );
    let next_target = match derived {
        Some((entry, _promoted)) => Some(entry),
        None if with_alias != *target => {
            let mut entry = with_alias;
            if let Some(meta) = entry.entry.as_mut() {
                meta.revision += 1;
                meta.updated_at = stamp.now;
                meta.updated_by = stamp.device.clone();
            }
            Some(entry)
        }
        None => None,
    };
    plan.target = next_target.filter(|next| {
        !super::merge::same_account_entry(next, target)
            || next.account.aliases != target.account.aliases
    });

    // 3. The absorbed entry, a deletion tombstone naming the target.
    if merged_into(absorbed) != Some(target.account.name.as_str()) {
        let mut tombstone = account_with_state(absorbed, EntryState::Removed, stamp);
        if let Some(meta) = tombstone.entry.as_mut() {
            meta.merged_into = Some(target.account.name.clone());
        }
        plan.absorbed = Some(tombstone);
    }
    plan
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kind::CredentialKind;
    use crate::test_utils::TestLog;
    use crate::types::AgentSoftware;
    use crate::vault_account::entry::tests_support::credential_entry;
    use crate::vault_account::entry::{AccountEntryMeta, CredentialReuse};
    use chrono::{DateTime, TimeZone as _, Utc};
    use serde_json::json;

    fn at(minute: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 10, 27, 11, minute, 0).unwrap()
    }

    fn stamp() -> MergeStamp {
        MergeStamp {
            device: "dev-a".into(),
            now: at(30),
        }
    }

    fn identity(hash: &str, source: IdentitySource) -> AccountIdentity {
        AccountIdentity {
            provider_account_sha256: hash.repeat(32),
            source,
            limit_provider: "openai-chatgpt".into(),
        }
    }

    fn account(name: &str, minute: u32) -> Account {
        let mut account = Account::new(name.into(), AgentSoftware::Codex);
        account.created = at(minute);
        account.credential_kind = Some(CredentialKind::RotatingToken);
        account
    }

    fn entry_of(
        name: &str,
        minute: u32,
        id: AccountIdentity,
    ) -> (RegistryVaultPayload, Vec<CredentialEntry>) {
        let mut credential = credential_entry();
        credential.account.name = name.into();
        credential.account.created = at(minute);
        credential.credential.id = format!("c-00000000000{minute}");
        credential.credential.label = "proxy-host".into();
        let mut payload = RegistryVaultPayload::tombstone(
            &account(name, minute),
            credential.holder.clone().unwrap(),
        );
        payload.entry = Some(AccountEntryMeta::first("dev-c", id, at(minute)));
        (payload, vec![credential])
    }

    /// Two claimed identities that differ are never merged; equal ones need
    /// no prompt; anything else needs the assertion.
    #[test]
    fn a_merge_needs_one_identity_or_the_operators_assertion() {
        let _log = TestLog::new("vault_account_merge_requirements");
        let (a, a_creds) = entry_of("work-a", 1, identity("aa", IdentitySource::Claims));
        let (b, b_creds) = entry_of("work-b", 2, identity("bb", IdentitySource::Claims));
        let (c, c_creds) = entry_of("work-c", 3, identity("aa", IdentitySource::Claims));
        let (u, u_creds) = entry_of("work-u", 4, AccountIdentity::unknown("openai-chatgpt"));
        let sides = |x: &'_ (RegistryVaultPayload, Vec<CredentialEntry>),
                     y: &'_ (RegistryVaultPayload, Vec<CredentialEntry>)| {
            (x.0.clone(), x.1.clone(), y.0.clone(), y.1.clone())
        };
        let check = |s: (
            RegistryVaultPayload,
            Vec<CredentialEntry>,
            RegistryVaultPayload,
            Vec<CredentialEntry>,
        )| {
            merge_requirements(MergeSides {
                absorbed: &s.0,
                absorbed_credentials: &s.1,
                target: &s.2,
                target_credentials: &s.3,
            })
        };
        let a_ = (a.clone(), a_creds.clone());
        assert_eq!(
            check(sides(&a_, &(b.clone(), b_creds.clone()))),
            Err(MergeRefusal::AccountIdentityMismatch)
        );
        assert_eq!(check(sides(&a_, &(c.clone(), c_creds.clone()))), Ok(false));
        assert_eq!(check(sides(&a_, &(u.clone(), u_creds.clone()))), Ok(true));
        assert_eq!(check(sides(&a_, &a_)), Err(MergeRefusal::SameAccount));
    }

    /// The plan re-records the absorbed credentials under the target (label
    /// suffixed, id and holder kept), adds the alias and tombstones the
    /// absorbed entry; planning again after it ran writes nothing.
    #[test]
    fn a_merge_re_records_credentials_and_is_idempotent() {
        let log = TestLog::new("vault_account_merge_plan");
        let (absorbed, absorbed_creds) =
            entry_of("work-b", 2, identity("aa", IdentitySource::Claims));
        let (target, target_creds) = entry_of("work-a", 1, identity("aa", IdentitySource::Claims));
        let plan = plan_merge(
            MergeSides {
                absorbed: &absorbed,
                absorbed_credentials: &absorbed_creds,
                target: &target,
                target_credentials: &target_creds,
            },
            &account("work-a", 1),
            &stamp(),
        );
        log.append(format!("{plan:?}"));
        assert_eq!(plan.credentials.len(), 1);
        let moved = &plan.credentials[0];
        assert_eq!(moved.account.name, "work-a");
        assert_eq!(moved.account.created, target.account.created);
        assert_eq!(moved.credential.id, absorbed_creds[0].credential.id);
        assert_eq!(moved.credential.label, "proxy-host-2");
        assert_eq!(moved.holder, absorbed_creds[0].holder);
        let next_target = plan.target.clone().expect("the alias is added");
        assert_eq!(next_target.account.aliases, vec!["work-b".to_string()]);
        let tombstone = plan.absorbed.clone().expect("the absorbed tombstone");
        assert_eq!(tombstone.lifecycle_state(), EntryState::Removed);
        assert_eq!(
            tombstone.entry.as_ref().unwrap().merged_into.as_deref(),
            Some("work-a")
        );

        // Run again after every write landed: nothing more to do.
        let mut all = target_creds.clone();
        all.extend(plan.credentials.iter().cloned());
        let again = MergeSides {
            absorbed: &tombstone,
            absorbed_credentials: &absorbed_creds,
            target: &next_target,
            target_credentials: &all,
        };
        assert_eq!(merge_requirements(again), Ok(false));
        let replan = plan_merge(again, &account("work-a", 1), &stamp());
        assert!(
            replan.credentials.is_empty() && replan.target.is_none() && replan.absorbed.is_none()
        );

        // Interrupted after the credentials: the rest is completed.
        let partial = MergeSides {
            absorbed: &absorbed,
            absorbed_credentials: &absorbed_creds,
            target: &target,
            target_credentials: &all,
        };
        let rest = plan_merge(partial, &account("work-a", 1), &stamp());
        assert!(rest.credentials.is_empty());
        assert!(rest.target.is_some() && rest.absorbed.is_some());
    }

    /// The absorbed account's primary reusable secret becomes a non-primary
    /// reusable credential of the target.
    #[test]
    fn an_absorbed_primary_secret_becomes_a_reusable_credential_of_the_target() {
        let _log = TestLog::new("vault_account_merge_primary");
        let (target, target_creds) = entry_of("work-a", 1, identity("aa", IdentitySource::Claims));
        let mut absorbed = RegistryVaultPayload::from_account(
            &account("keys", 3),
            json!({"OPENAI_API_KEY": "fake-merge-key"}),
            None,
        );
        let mut meta = AccountEntryMeta::first("dev-c", AccountIdentity::unknown(""), at(3));
        meta.primary_credential = Some("c-0000000000p1".into());
        absorbed.entry = Some(meta);
        let mut primary = credential_entry();
        primary.account.name = "keys".into();
        primary.account.created = at(3);
        primary.credential.id = "c-0000000000p1".into();
        primary.credential.label = "api-key".into();
        primary.credential.kind = CredentialReuse::Reusable;
        primary.holder = None;
        primary.secret_in = Some(SECRET_IN_ACCOUNT_ENTRY.into());
        let plan = plan_merge(
            MergeSides {
                absorbed: &absorbed,
                absorbed_credentials: &[primary],
                target: &target,
                target_credentials: &target_creds,
            },
            &account("work-a", 1),
            &stamp(),
        );
        let moved = &plan.credentials[0];
        assert!(moved.secret_in.is_none());
        assert_eq!(
            moved.secret,
            Some(json!({"OPENAI_API_KEY": "fake-merge-key"}))
        );
        assert!(plan.absorbed.unwrap().credential.is_null());
    }
}
