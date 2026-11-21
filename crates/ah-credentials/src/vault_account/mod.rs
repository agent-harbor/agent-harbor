// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Accounts and the credentials minted in them, as the vault records them
//! (`specs/Vault-Account-Credentials.md`, decisions Q81-Q92, serving
//! VAR-AREQ1 and VAR-AREQ2 of `specs/Credentials-Management.md`).
//!
//! An **account** is the subscription identity, listed once with its state,
//! plan and limits; a **credential** is one thing minted in it: a sign-in
//! (a rotating token family, exactly one holder device) or a reusable secret
//! (sealed for every device). Several devices can each hold a credential of
//! one account, so one account is used on several devices at once without
//! any refresh token being used by two of them.
//!
//! This module is the data model and its pure rules; the CLI moves the
//! objects through the vault (`ah-cli`'s `credentials::vault_accounts`):
//!
//! - [`identity`]: the account identity read from a credential's claims
//!   (Q82);
//! - [`entry`]: the account entry's `entry` object, the credential entry and
//!   the credential status object (Q83, Q87);
//! - [`merge`]: merging concurrent versions of an entry (Q71, Q88);
//! - [`selector`]: `<agent>:<name>[/<credential>]` (Q89);
//! - [`view`]: the local registry as a view of the vault and what `list` /
//!   `status` show of it (Q67, Q90);
//! - [`attach`]: whether a new credential may be recorded in an account
//!   (Q82, Q84, Q85);
//! - [`lifecycle`]: retire and remove at both levels, and the account entry
//!   derived from its credentials (Q83, Q89);
//! - [`account_merge`]: the operator's merge of two accounts (Q82 rule 5);
//! - [`handover`]: the journals of a handover (Q72, Q92);
//! - [`on_demand`]: unattended minting by the daemon (Q85);
//! - [`pool`]: an account's pool of credentials, its members (VAR-AREQ3,
//!   Q124, Q126).

pub mod account_merge;
pub mod attach;
pub mod entry;
pub mod handover;
pub mod identity;
pub mod lifecycle;
pub mod merge;
pub mod on_demand;
pub mod pool;
pub mod selector;
pub mod view;

#[cfg(test)]
mod compat_tests;

pub use account_merge::{MergePlan, MergeRefusal, MergeSides, merge_requirements, plan_merge};
pub use attach::{
    ACCOUNT_EXISTS_UNDER_OTHER_NAME, ACCOUNT_IDENTITY_MISMATCH, AccountSide, AttachRefusal,
    IMPORT_INTO_EXISTING_ACCOUNT, NewCredential, Requirements, UNATTENDED_IDENTITY_UNKNOWN,
    account_with_same_identity, attach_requirements, identity_after_attach,
};
pub use entry::{
    ACCOUNT_CREDENTIAL_FORMAT, AccountEntryMeta, CREDENTIAL_STATUS_FORMAT, CredentialAccountRef,
    CredentialEntry, CredentialEntryMeta, CredentialInfo, CredentialReuse, CredentialStatus,
    EntryState, HolderCustody, HolderServes, HolderStateReport, MintedBy,
    RECENT_REFRESH_TOKEN_HASHES, SECRET_IN_ACCOUNT_ENTRY, StatusAccountRef, claim_credential_id,
    credential_entry_id, credential_status_id, is_credential_id, is_credential_object_of,
    new_credential_id, remember_refresh_token_hash,
};
pub use identity::{
    AccountIdentity, IDENTITY_DOMAIN, IdentitySource, identity_hash, identity_of,
    identity_of_claude_token_response,
};
pub use lifecycle::{
    DeriveInput, account_with_standing, account_with_state, credential_with_state,
    derive_account_entry, effective_state, holders_elsewhere, removed_status,
};
pub use merge::{
    MergeStamp, account_revision, custody_winner, first_claim_yields, merge_account_entries,
    merge_credential_entries, merge_identity, same_account_entry, same_credential_entry,
    same_entry_meta, status_supersedes,
};
pub use on_demand::{MintingConfig, OnDemandDecision, OnDemandInput, on_demand_decision};
pub use pool::{is_pool_member, pool_members};
pub use selector::{Selector, SelectorError};
pub use view::{
    AccountListFields, AccountVaultView, CredentialListEntry, HolderListView, HolderStateListView,
    HolderStateView, LocalCredential, ProjectionReport, VaultSnapshot, active_credential,
    compatibility_holder, credential_list_entries, custodian_devices, project,
};

/// The code of a login whose identity differs from the vault's account of
/// the same name (decision Q68, kept by Q88): neither retired nor attached.
pub const ACCOUNT_NAME_TAKEN: &str = "account_name_taken";

/// The code of a login whose refresh token hashes to one the account
/// records (Q84): a copy, never recorded as a credential.
pub const REFRESH_TOKEN_SHARED: &str = "refresh_token_shared";

/// The code of a login whose account cannot be decided without the
/// operator's assertion (Q82 rule 3), because either identity is unknown.
pub const IDENTITY_ASSERTION_REQUIRED: &str = "identity_assertion_required";

/// The code of a local launch of an account whose secret is held by another
/// device (decision Q68).
pub const CREDENTIAL_HELD_ELSEWHERE: &str = "credential_held_elsewhere";
