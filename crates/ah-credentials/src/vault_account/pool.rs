// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The pool of an account: which of its credentials are pool members
//! (`specs/Vault-Account-Credentials.md` § Pooled credentials, admission and
//! central assignment (VAR-AREQ3); decisions Q124 and Q126, serving
//! VAR-AREQ3 of `specs/Credentials-Management.md`).
//!
//! **Membership.** The pool is the set of the account's non-reusable
//! credentials: rotating token families, each with exactly one holder (Q84).
//! A reusable credential (an API key, a setup token, a Google login) is never
//! a member, whatever its state: it is used only when a capability or scope it
//! uniquely provides is explicitly requested, and an empty pool never falls
//! back to it (Q126). A member must be active and recorded in the vault: a
//! login this device stores that the vault has not recorded yet (not synced,
//! or withheld by the publish) has passed none of the vault's checks, so it
//! is listed but is not a member until the vault records it.
//!
//! **Growth.** The pool grows only by a sign-in (Q124, Q85). This module
//! decides nothing about growth itself: a candidate becomes a member only by
//! being recorded as a credential, and recording one is refused
//! (`refresh_token_shared`) when its refresh token hashes to one the account
//! records ([`super::attach::attach_requirements`], Q84). A member is
//! therefore never a copy of another, and no two members share a family.
//!
//! The membership rule is a pure function of a credential's reuse kind, state
//! and vault presence, so every surface that lists credentials
//! (`ah credentials list --json`, the `status --json` REST shape) marks the
//! same members ([`super::CredentialListEntry::pool_member`]).

use super::entry::{CredentialReuse, EntryState};
use super::view::CredentialListEntry;

/// Whether a credential of this reuse kind, state and vault presence is a
/// pool member (Q124, Q126): a non-reusable credential, active, that the
/// vault records.
pub fn is_pool_member(kind: CredentialReuse, state: EntryState, in_vault: bool) -> bool {
    kind == CredentialReuse::NonReusable && state == EntryState::Active && in_vault
}

/// The pool members among an account's listed credentials, in listing
/// order. Members are interchangeable (Q125): the order carries no
/// preference.
pub fn pool_members(entries: &[CredentialListEntry]) -> Vec<&CredentialListEntry> {
    entries.iter().filter(|entry| entry.pool_member).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kind::CredentialKind;
    use crate::test_utils::TestLog;
    use crate::vault_account::{LocalCredential, credential_list_entries};
    use crate::{Account, AgentSoftware, HolderRecord};

    fn holder(device: &str) -> HolderRecord {
        serde_json::from_value(serde_json::json!({
            "device": device,
            "since": "2026-11-01T00:00:00Z",
        }))
        .expect("a holder record")
    }

    fn credential(
        id: &str,
        label: &str,
        kind: CredentialReuse,
        credential_kind: CredentialKind,
        holder_device: Option<&str>,
        state: EntryState,
    ) -> LocalCredential {
        LocalCredential {
            id: id.to_string(),
            label: label.to_string(),
            kind,
            credential_kind: Some(credential_kind),
            holder: holder_device.map(holder),
            state,
            in_vault: true,
            ..LocalCredential::default()
        }
    }

    /// An account holding every kind the vault records: two sign-ins on two
    /// holders, a retired sign-in, a Claude setup token and an API key.
    fn mixed_account() -> Account {
        let mut account = Account::new("work".to_string(), AgentSoftware::Claude);
        account.credentials = vec![
            credential(
                "c-000000000001",
                "desk",
                CredentialReuse::NonReusable,
                CredentialKind::RotatingToken,
                Some("dev-desk"),
                EntryState::Active,
            ),
            credential(
                "c-000000000002",
                "laptop",
                CredentialReuse::NonReusable,
                CredentialKind::RotatingToken,
                Some("dev-laptop"),
                EntryState::Active,
            ),
            credential(
                "c-000000000003",
                "old-desk",
                CredentialReuse::NonReusable,
                CredentialKind::RotatingToken,
                Some("dev-desk"),
                EntryState::Retired,
            ),
            credential(
                "c-000000000004",
                "setup-token",
                CredentialReuse::Reusable,
                CredentialKind::LongLivedIssuedToken,
                None,
                EntryState::Active,
            ),
            credential(
                "c-000000000005",
                "api-key",
                CredentialReuse::Reusable,
                CredentialKind::StaticKey,
                None,
                EntryState::Active,
            ),
        ];
        account
    }

    /// M27.1 `pool_excludes_reusable_setup_token_and_api_key` (Q124, Q126):
    /// an account recording a setup token and an API key beside two active
    /// sign-ins lists only the two sign-ins as pool members; both reusable
    /// kinds are absent from the pool listing, while still listed as the
    /// account's credentials. A retired sign-in is not a member either.
    #[test]
    fn pool_excludes_reusable_setup_token_and_api_key() {
        let log = TestLog::new("pool_excludes_reusable_setup_token_and_api_key");
        let account = mixed_account();
        let entries = credential_list_entries(&account, Some("dev-desk"), false);
        log.append(format!("listed: {entries:?}"));
        assert_eq!(entries.len(), 5, "every credential is still listed");

        let pool: Vec<&str> =
            pool_members(&entries).iter().map(|member| member.label.as_str()).collect();
        assert_eq!(pool, ["desk", "laptop"], "the pool is the active sign-ins");
        for reusable in ["setup-token", "api-key"] {
            let entry = entries
                .iter()
                .find(|entry| entry.label == reusable)
                .expect("the reusable credential is listed");
            assert!(!entry.pool_member, "{reusable} is never a pool member");
            assert!(
                !pool.contains(&reusable),
                "{reusable} is absent from the pool"
            );
        }
        let retired = entries.iter().find(|entry| entry.label == "old-desk").unwrap();
        assert!(!retired.pool_member, "a retired sign-in is not a member");

        // Every member carries its holder, and the listing shape the CLI and
        // the REST status serve marks membership in its JSON.
        for member in pool_members(&entries) {
            assert!(member.holder.is_some(), "{} lists its holder", member.label);
        }
        let json = serde_json::to_value(&entries).expect("serialize the listing");
        let pooled: Vec<&str> = json
            .as_array()
            .unwrap()
            .iter()
            .filter(|entry| entry["pool_member"] == true)
            .map(|entry| entry["label"].as_str().unwrap())
            .collect();
        assert_eq!(pooled, ["desk", "laptop"]);
    }

    /// The membership rule over every combination: only an active,
    /// vault-recorded non-reusable credential is a member.
    #[test]
    fn membership_needs_a_recorded_active_rotating_family() {
        let _log = TestLog::new("pool_membership_rule");
        for kind in [CredentialReuse::NonReusable, CredentialReuse::Reusable] {
            for state in [EntryState::Active, EntryState::Retired, EntryState::Removed] {
                for in_vault in [true, false] {
                    assert_eq!(
                        is_pool_member(kind, state, in_vault),
                        kind == CredentialReuse::NonReusable
                            && state == EntryState::Active
                            && in_vault,
                        "{kind:?} {state:?} in_vault={in_vault}"
                    );
                }
            }
        }
    }

    /// A login this device stores that the vault has not recorded (listed as
    /// not yet in the vault) has passed none of the vault's checks, so it is
    /// not a member until the vault records it.
    #[test]
    fn an_unrecorded_login_is_listed_but_not_a_member() {
        let _log = TestLog::new("pool_unrecorded_login");
        let mut account = Account::new("solo".to_string(), AgentSoftware::Codex);
        account.credential_kind = Some(CredentialKind::RotatingToken);
        let entries = credential_list_entries(&account, Some("dev-a"), true);
        assert_eq!(entries.len(), 1, "the login stored here is listed");
        assert!(!entries[0].in_vault);
        assert!(pool_members(&entries).is_empty());
    }
}
