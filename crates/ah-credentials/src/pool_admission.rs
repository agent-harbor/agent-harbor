// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The pool's admission hook: which held-back accounts an account's pool of
//! credentials keeps admissible (`specs/Credentials-Management.md`
//! VAR-AREQ3; `specs/Vault-Account-Credentials.md` § Pooled credentials,
//! admission and central assignment, decisions Q120, Q121, Q124, Q125 and
//! Q86; milestone M27.2 of `milestones/Credential-Automation.milestones.org`).
//!
//! # Where it acts
//!
//! The scored selection of
//! `specs/Remote-LLM-Proxy-Account-Selection.md` (step 4) takes its
//! candidates without "the accounts the limit book holds as limited", and
//! then applies the five-hour admission stage ([`crate::admission`], through
//! [`crate::selection::select_assignments_admitted`]) to what is left. The
//! pool acts on that held-back set and on nothing else (Q120): it decides
//! which held accounts are released back to the candidates, and the existing
//! stages (the five-hour gate, the score, the load fallback) then choose
//! among the admissible accounts exactly as before. It adds no dispatcher,
//! no routing rule and no ordering (Q121); a selection whose held set the
//! pool does not change is the selection without the pool.
//!
//! # The rule
//!
//! An account is held back for one of two causes, and the pool answers them
//! differently:
//!
//! - **The account's shared limit** ([`HoldCause::SharedLimit`]): a usage
//!   limit the provider meters on the account. Every member shares it (Q86),
//!   so a member that exhausted it makes the account, not only that member,
//!   inadmissible until the reset. The pool never releases it, and every
//!   member is reported skipped for it.
//! - **A fault of the tried member** ([`HoldCause::TriedMember`]): the
//!   credential the account was tried with is exhausted or unusable by
//!   itself (its own authentication fault; account health, decision Q95).
//!   The account is kept admissible while its pool holds a currently unused,
//!   usable member (Q120), and the kept member's id is named for the record
//!   (Q124). Otherwise it stays held, and each member's reason is reported.
//!
//! A pool member is what [`crate::vault_account::pool::is_pool_member`]
//! decides (an active, vault-recorded non-reusable credential): a reusable
//! credential is never a member and never a fallback (Q126). It is *usable*
//! here when it has a holder to serve it (Q84), is not the tried member, and
//! is not *in use*: no open or assigned claim of the claim authority names it
//! ([`crate::pool_claim`], Q122). Members are interchangeable (Q125): the
//! first usable member in id order is named, which is a deterministic record,
//! not a preference.
//!
//! Everything here is a pure function of its inputs (`MAS-INV7`): no clock,
//! no I/O.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use crate::Account;
use crate::vault_account::pool::is_pool_member;

/// Why the selection holds an account back before the pool is consulted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HoldCause {
    /// A usage limit of the account itself, shared by all its members (Q86).
    SharedLimit,
    /// The tried member's own fault: its credential is exhausted or
    /// unusable, which another member's credential is not.
    TriedMember,
}

/// Why a pool member could not keep its account admissible.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum MemberSkip {
    /// The account's shared limit holds every member (Q86).
    SharedLimit,
    /// The member is the one the account was tried with, and it is the
    /// cause of the hold.
    TriedMember,
    /// An open or assigned claim names the member (Q122): it serves another
    /// computer now.
    InUse,
    /// No device holds the member, so none can serve it (Q84).
    NoHolder,
}

impl MemberSkip {
    /// The stable spelling of the reason, for logs and records.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SharedLimit => "shared_account_limit",
            Self::TriedMember => "tried_member_unusable",
            Self::InUse => "member_in_use",
            Self::NoHolder => "member_has_no_holder",
        }
    }
}

/// One pool member that could not keep its account admissible, by id; never
/// a token (Q124).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct SkippedMember {
    /// The member's credential id.
    pub member_id: String,
    /// Why it was skipped.
    pub reason: MemberSkip,
}

/// What the pool decided for one held account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PoolVerdict {
    /// The account stays admissible: `member_id` is an unused, usable member
    /// (Q120), named for the record (Q124).
    Kept {
        /// The kept member's credential id.
        member_id: String,
    },
    /// The account stays held; `skipped` gives each member's reason, in id
    /// order (empty when the account has no pool member at all).
    Held {
        /// Every member of the account's pool, with why it was skipped.
        skipped: Vec<SkippedMember>,
    },
}

/// The pool's answer over one selection's held set.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PoolAdmission {
    /// The accounts that stay held back: the input held set without the
    /// accounts the pool kept. This is what the selection's `limited` set
    /// becomes.
    pub held: HashSet<String>,
    /// The verdict for every account of the input held set, by name.
    pub verdicts: BTreeMap<String, PoolVerdict>,
}

impl PoolAdmission {
    /// The member the pool kept `account` admissible with, if it did.
    pub fn kept_member(&self, account: &str) -> Option<&str> {
        match self.verdicts.get(account) {
            Some(PoolVerdict::Kept { member_id }) => Some(member_id),
            _ => None,
        }
    }
}

/// The verdict for one held `account`, held for `cause`, while the members
/// in `in_use` are named by an open or assigned claim. `tried` is the id of
/// the member the account was tried with, when the caller knows it;
/// otherwise the account's primary credential is taken as the tried one.
pub fn pool_verdict(
    account: &Account,
    cause: HoldCause,
    tried: Option<&str>,
    in_use: &HashSet<String>,
) -> PoolVerdict {
    let tried_id: Option<&str> = tried.or_else(|| {
        account
            .credentials
            .iter()
            .find(|credential| credential.primary)
            .map(|credential| credential.id.as_str())
    });
    let mut members: Vec<_> = account
        .credentials
        .iter()
        .filter(|credential| is_pool_member(credential.kind, credential.state, credential.in_vault))
        .collect();
    members.sort_by(|a, b| a.id.cmp(&b.id));

    let mut skipped = Vec::new();
    for member in members {
        let reason = if cause == HoldCause::SharedLimit {
            Some(MemberSkip::SharedLimit)
        } else if Some(member.id.as_str()) == tried_id {
            Some(MemberSkip::TriedMember)
        } else if in_use.contains(&member.id) {
            Some(MemberSkip::InUse)
        } else if member.holder.is_none() {
            Some(MemberSkip::NoHolder)
        } else {
            None
        };
        match reason {
            None => {
                return PoolVerdict::Kept {
                    member_id: member.id.clone(),
                };
            }
            Some(reason) => skipped.push(SkippedMember {
                member_id: member.id.clone(),
                reason,
            }),
        }
    }
    PoolVerdict::Held { skipped }
}

/// The pool's admission hook over a selection's held set: `holds` maps each
/// held account's name to its cause, `accounts` are the selection's accounts
/// (a held name with no account is kept held), and `in_use` returns the
/// members an open or assigned claim names for an account.
///
/// With no held account, or none the pool keeps, [`PoolAdmission::held`] is
/// exactly the input held set, and the selection that follows is the
/// selection without the pool (Q121).
pub fn apply_pool_admission(
    accounts: &[Account],
    holds: &BTreeMap<String, HoldCause>,
    in_use: &dyn Fn(&str) -> HashSet<String>,
) -> PoolAdmission {
    let mut admission = PoolAdmission::default();
    for (name, cause) in holds {
        let verdict = match accounts.iter().find(|account| &account.name == name) {
            Some(account) => pool_verdict(account, *cause, None, &in_use(name)),
            None => PoolVerdict::Held {
                skipped: Vec::new(),
            },
        };
        if !matches!(verdict, PoolVerdict::Kept { .. }) {
            admission.held.insert(name.clone());
        }
        admission.verdicts.insert(name.clone(), verdict);
    }
    admission
}

/// The claim owner's view of which pool members are in use: the members an
/// open or assigned claim names (Q122). A selection site that has this view
/// has the pool enabled; one without it (no claim owner is configured) holds
/// back exactly as it did before the pool (Q121).
pub trait PoolMemberUse: std::fmt::Debug + Send + Sync {
    /// The ids of `account`'s members that an open or assigned claim names.
    fn members_in_use(&self, account: &str) -> HashSet<String>;
}

/// The members an account's pool would report skipped, as a set of ids, for
/// a caller that only needs to know which members were considered.
pub fn skipped_ids(verdict: &PoolVerdict) -> BTreeSet<&str> {
    match verdict {
        PoolVerdict::Kept { .. } => BTreeSet::new(),
        PoolVerdict::Held { skipped } => {
            skipped.iter().map(|member| member.member_id.as_str()).collect()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kind::CredentialKind;
    use crate::test_utils::TestLog;
    use crate::vault_account::{CredentialReuse, EntryState, LocalCredential};
    use crate::{AgentSoftware, HolderRecord};

    fn holder(device: &str) -> HolderRecord {
        serde_json::from_value(serde_json::json!({
            "device": device,
            "since": "2026-11-01T00:00:00Z",
        }))
        .expect("a holder record")
    }

    fn member(id: &str, holder_device: Option<&str>, primary: bool) -> LocalCredential {
        LocalCredential {
            id: id.to_string(),
            label: id.to_string(),
            kind: CredentialReuse::NonReusable,
            credential_kind: Some(CredentialKind::RotatingToken),
            holder: holder_device.map(holder),
            state: EntryState::Active,
            in_vault: true,
            primary,
            ..LocalCredential::default()
        }
    }

    fn reusable(id: &str) -> LocalCredential {
        LocalCredential {
            id: id.to_string(),
            label: id.to_string(),
            kind: CredentialReuse::Reusable,
            credential_kind: Some(CredentialKind::StaticKey),
            state: EntryState::Active,
            in_vault: true,
            ..LocalCredential::default()
        }
    }

    /// An account whose tried member `c-1` is on `dev-a`, with a second
    /// member `c-2` on `dev-b` and an API key (never a member, Q126).
    fn two_member_account() -> Account {
        let mut account = Account::new("work".to_string(), AgentSoftware::Claude);
        account.credentials = vec![
            member("c-1", Some("dev-a"), true),
            member("c-2", Some("dev-b"), false),
            reusable("k-1"),
        ];
        account
    }

    fn holds(cause: HoldCause) -> BTreeMap<String, HoldCause> {
        BTreeMap::from([("work".to_string(), cause)])
    }

    /// M27.2 `admission_keeps_account_when_tried_member_exhausted_and_pool_has_usable`
    /// (Q120): the tried member is unusable, another unused usable member is
    /// on another holder; the account leaves the held set and the kept
    /// member is named.
    #[test]
    fn admission_keeps_account_when_tried_member_exhausted_and_pool_has_usable() {
        let log = TestLog::new("admission_keeps_account_when_tried_member_exhausted");
        let accounts = [two_member_account()];
        let admission = apply_pool_admission(&accounts, &holds(HoldCause::TriedMember), &|_| {
            HashSet::new()
        });
        log.append(format!("{admission:?}"));
        assert!(admission.held.is_empty(), "the account is admissible again");
        assert_eq!(admission.kept_member("work"), Some("c-2"));
    }

    /// M27.2 `admission_drops_account_when_pool_has_no_usable_member` (Q120,
    /// Q124): the same account, but its other member is in use; it stays
    /// held, and each member's reason is reported (by id, never a token). The
    /// API key is not considered (Q126).
    #[test]
    fn admission_drops_account_when_pool_has_no_usable_member() {
        let log = TestLog::new("admission_drops_account_when_pool_has_no_usable_member");
        let accounts = [two_member_account()];
        let admission = apply_pool_admission(&accounts, &holds(HoldCause::TriedMember), &|_| {
            HashSet::from(["c-2".to_string()])
        });
        log.append(format!("{admission:?}"));
        assert!(admission.held.contains("work"));
        assert_eq!(
            admission.verdicts["work"],
            PoolVerdict::Held {
                skipped: vec![
                    SkippedMember {
                        member_id: "c-1".into(),
                        reason: MemberSkip::TriedMember,
                    },
                    SkippedMember {
                        member_id: "c-2".into(),
                        reason: MemberSkip::InUse,
                    },
                ],
            }
        );
        // A member no device holds cannot serve either.
        let mut orphaned = two_member_account();
        orphaned.credentials[1].holder = None;
        let admission = apply_pool_admission(&[orphaned], &holds(HoldCause::TriedMember), &|_| {
            HashSet::new()
        });
        assert!(admission.held.contains("work"));
        assert_eq!(
            skipped_ids(&admission.verdicts["work"]),
            BTreeSet::from(["c-1", "c-2"])
        );
        assert!(matches!(
            &admission.verdicts["work"],
            PoolVerdict::Held { skipped } if skipped[1].reason == MemberSkip::NoHolder
        ));
    }

    /// M27.2 `shared_account_limit_blocks_all_members` (Q86): a member that
    /// exhausted the account's shared limit makes every member inadmissible,
    /// however many are unused.
    #[test]
    fn shared_account_limit_blocks_all_members() {
        let log = TestLog::new("shared_account_limit_blocks_all_members");
        let mut account = two_member_account();
        account.credentials.push(member("c-3", Some("dev-c"), false));
        let admission = apply_pool_admission(&[account], &holds(HoldCause::SharedLimit), &|_| {
            HashSet::new()
        });
        log.append(format!("{admission:?}"));
        assert!(admission.held.contains("work"));
        let PoolVerdict::Held { skipped } = &admission.verdicts["work"] else {
            panic!("a shared limit is never released by the pool");
        };
        assert_eq!(skipped.len(), 3, "every member is reported");
        assert!(skipped.iter().all(|member| member.reason == MemberSkip::SharedLimit));
    }

    /// An account with no pool member (only a reusable credential) is never
    /// kept: an empty pool has no fallback to a reusable credential (Q126).
    #[test]
    fn an_empty_pool_never_falls_back_to_a_reusable_credential() {
        let _log = TestLog::new("pool_admission_no_reusable_fallback");
        let mut account = Account::new("keyed".to_string(), AgentSoftware::Claude);
        account.credentials = vec![reusable("k-1"), reusable("k-2")];
        let holds = BTreeMap::from([("keyed".to_string(), HoldCause::TriedMember)]);
        let admission = apply_pool_admission(&[account], &holds, &|_| HashSet::new());
        assert!(admission.held.contains("keyed"));
        assert_eq!(
            admission.verdicts["keyed"],
            PoolVerdict::Held { skipped: vec![] }
        );
    }

    /// With nothing held the pool changes nothing.
    #[test]
    fn nothing_held_is_unchanged() {
        let _log = TestLog::new("pool_admission_nothing_held");
        let admission = apply_pool_admission(&[two_member_account()], &BTreeMap::new(), &|_| {
            HashSet::new()
        });
        assert_eq!(admission, PoolAdmission::default());
    }
}
