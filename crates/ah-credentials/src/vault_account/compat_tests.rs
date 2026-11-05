// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What a release from before the two-level model makes of its objects
//! (`specs/Vault-Account-Credentials.md` § The account entry, decision Q83;
//! Verification 8 of `specs/Vault-Account-Credentials-Migration.md`).
//!
//! The older release's parser is frozen here: the envelope and holder record
//! exactly as `vault_payload.rs` and `types.rs` declared them before this
//! design (commit `68b5d316e`), and the decisions its `materialize_one`
//! takes on what it parses (`ah-cli/src/credentials/vault_bridge.rs` at that
//! commit): an object whose id does not start with `acct_` is never opened;
//! a deletion tombstone removes; a holder tombstone retires local copies on
//! every device except its holder and materializes nothing; a live envelope
//! is materialized unless it is rotating.

use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::Value;

use crate::test_utils::TestLog;
use crate::types::{Account, AgentSoftware, HolderRecord};
use crate::vault_account::{
    AccountEntryMeta, AccountIdentity, CREDENTIAL_STATUS_FORMAT, CredentialStatus, EntryState,
    HolderCustody, HolderServes, HolderStateReport, StatusAccountRef,
};
use crate::vault_payload::RegistryVaultPayload;

/// The holder record as the older release declared it.
#[allow(dead_code)]
#[derive(Debug, Deserialize)]
struct OldHolderRecord {
    device: String,
    since: DateTime<Utc>,
    #[serde(default)]
    handed_over_refresh_token_sha256: String,
    #[serde(default)]
    last_refresh: Option<DateTime<Utc>>,
    #[serde(default)]
    last_refresh_error: String,
    #[serde(default)]
    last_refresh_error_reason: String,
}

/// The account metadata as the older release declared it.
#[allow(dead_code)]
#[derive(Debug, Deserialize)]
struct OldAccountMeta {
    name: String,
    agent: AgentSoftware,
    #[serde(default)]
    aliases: Vec<String>,
    #[serde(default)]
    encrypted: bool,
    #[serde(default)]
    credential_kind: Option<crate::kind::CredentialKind>,
    #[serde(default)]
    browser_profile: Option<String>,
    created: DateTime<Utc>,
    status: crate::types::AccountStatus,
}

/// The envelope as the older release declared it.
#[allow(dead_code)]
#[derive(Debug, Deserialize)]
struct OldPayload {
    format: String,
    account: OldAccountMeta,
    credential: Value,
    #[serde(default)]
    last_refresh: Option<String>,
    #[serde(default, rename = "expiresAt")]
    expires_at: Option<String>,
    #[serde(default)]
    tombstone: bool,
    #[serde(default)]
    holder: Option<OldHolderRecord>,
    #[serde(default)]
    deleted_at: Option<DateTime<Utc>>,
    #[serde(default)]
    handover_to: Option<String>,
}

/// The older release's `RegistryVaultPayload::parse`.
fn old_parse(plaintext: &[u8]) -> Option<OldPayload> {
    let payload: OldPayload = serde_json::from_slice(plaintext).ok()?;
    (payload.format == crate::REGISTRY_VAULT_PAYLOAD_FORMAT).then_some(payload)
}

/// What the older release's `materialize_one` does with a pulled object.
#[derive(Debug, PartialEq, Eq)]
enum OldOutcome {
    /// Never opened: `materialize_into_registry` filters ids on `acct_`.
    NotAnAccountObject,
    /// Opened, but not an envelope: skipped.
    NotAnEnvelope,
    /// A deletion tombstone: removes the local copy of a shareable account
    /// created before it; seals nothing over it.
    Removal,
    /// A holder tombstone: retires the local copies on every device but
    /// the holder; materializes nothing.
    HolderTombstone { holder: String },
    /// A live envelope it materializes.
    Materialize,
    /// A live envelope of a rotating login: refused.
    RefusedRotating,
}

fn old_materialize(id: &str, plaintext: &[u8]) -> OldOutcome {
    if !id.starts_with("acct_") {
        return OldOutcome::NotAnAccountObject;
    }
    let Some(payload) = old_parse(plaintext) else {
        return OldOutcome::NotAnEnvelope;
    };
    if payload.tombstone && payload.deleted_at.is_some() {
        return OldOutcome::Removal;
    }
    if payload.tombstone {
        return match payload.holder {
            Some(holder) => OldOutcome::HolderTombstone {
                holder: holder.device,
            },
            // A holder tombstone without a holder is ignored by the older
            // release, which would then reseal over it: never written.
            None => OldOutcome::NotAnEnvelope,
        };
    }
    if crate::held::is_single_holder_login(
        payload.account.agent,
        payload.account.credential_kind,
        &payload.credential,
    ) {
        return OldOutcome::RefusedRotating;
    }
    OldOutcome::Materialize
}

fn new_holder() -> HolderRecord {
    let mut holder = HolderRecord::new("dev-custodian", "ab".repeat(32));
    holder.device_name = Some("proxy-host".into());
    holder.serves = Some(HolderServes::LlmProxy);
    holder.custody = Some(HolderCustody::Held);
    holder.handover_from = None;
    holder
}

fn meta(state: EntryState) -> AccountEntryMeta {
    let mut meta = AccountEntryMeta::first(
        "dev-custodian",
        AccountIdentity::unknown("openai-chatgpt"),
        Utc::now(),
    );
    meta.state = state;
    meta.revision = 9;
    meta.primary_credential = None;
    meta
}

/// The account entry of an account with a non-reusable credential keeps
/// the holder-tombstone shape: an older release reads the compatibility
/// holder and retires its copies, exactly as it does today's tombstone.
#[test]
fn an_older_release_reads_the_new_account_entry_as_a_holder_tombstone() {
    let log = TestLog::new("vault_compat_held_entry");
    let account = Account::new("work-a".into(), AgentSoftware::Codex);
    let mut entry = RegistryVaultPayload::tombstone(&account, new_holder());
    entry.entry = Some(meta(EntryState::Active));
    let bytes = entry.to_bytes().unwrap();
    log.append(String::from_utf8_lossy(&bytes).replace(char::is_control, " "));
    let old = old_parse(&bytes).expect("the older parser reads the new entry");
    assert!(old.tombstone);
    assert!(old.credential.is_null());
    assert_eq!(old.holder.as_ref().unwrap().device, "dev-custodian");
    assert_eq!(
        old_materialize("acct_work-a_codex", &bytes),
        OldOutcome::HolderTombstone {
            holder: "dev-custodian".into()
        }
    );
    // And this release reads its own fields back.
    let new = RegistryVaultPayload::parse(&bytes).unwrap();
    assert_eq!(new.entry.as_ref().unwrap().revision, 9);
    assert_eq!(new.holder.unwrap().serves, Some(HolderServes::LlmProxy));
}

/// A retired account, and an active account without a credential, are
/// written as deletion tombstones: an older release removes its copy and
/// seals nothing over them.
#[test]
fn retired_and_credential_less_entries_read_as_removals() {
    let _log = TestLog::new("vault_compat_removals");
    let account = Account::new("old".into(), AgentSoftware::Codex);
    for state in [EntryState::Retired, EntryState::Active] {
        let mut entry = RegistryVaultPayload::deletion_tombstone(&account, Utc::now());
        entry.entry = Some(meta(state));
        let bytes = entry.to_bytes().unwrap();
        assert_eq!(
            old_materialize("acct_old_codex", &bytes),
            OldOutcome::Removal
        );
        assert_eq!(
            RegistryVaultPayload::parse(&bytes).unwrap().lifecycle_state(),
            state
        );
    }
}

/// An account whose primary credential is reusable keeps its sealed
/// credential envelope: an older release materializes it.
#[test]
fn a_primary_reusable_credential_is_materialized_by_an_older_release() {
    let _log = TestLog::new("vault_compat_primary_reusable");
    let account = Account::new("agy".into(), AgentSoftware::AntiGravity);
    let mut entry = RegistryVaultPayload::from_account(
        &account,
        serde_json::json!({"auth_method": "consumer", "token": {"refresh_token": "fake-google-refresh"}}),
        None,
    );
    let mut meta = meta(EntryState::Active);
    meta.primary_credential = Some("c-0123456789ab".into());
    entry.entry = Some(meta);
    let bytes = entry.to_bytes().unwrap();
    assert_eq!(
        old_materialize("acct_agy_agy", &bytes),
        OldOutcome::Materialize
    );
}

/// Credential entries and status objects live under ids an older release
/// never opens, and do not parse as its envelope either.
#[test]
fn credential_and_status_objects_are_invisible_to_an_older_release() {
    let _log = TestLog::new("vault_compat_credential_objects");
    let status = CredentialStatus {
        format: CREDENTIAL_STATUS_FORMAT.into(),
        account: StatusAccountRef {
            name: "work-a".into(),
            agent: AgentSoftware::Codex,
        },
        credential_id: "c-0123456789ab".into(),
        device: "dev-custodian".into(),
        custody_since: Utc::now(),
        sequence: 1,
        reported_at: Utc::now(),
        holder_state: HolderStateReport {
            state: "ok".into(),
            since: Utc::now(),
            reason: String::new(),
            last_refresh: None,
            access_expires_at: None,
        },
        plan: Some("plus".into()),
        limits: Vec::new(),
        recent_refresh_token_sha256: vec!["cd".repeat(32)],
    };
    let bytes = status.to_bytes().unwrap();
    assert_eq!(
        old_materialize(&status.object_id(), &bytes),
        OldOutcome::NotAnAccountObject
    );
    assert!(old_parse(&bytes).is_none());
    let credential = super::entry::tests_support::credential_entry();
    let bytes = credential.to_bytes().unwrap();
    assert_eq!(
        old_materialize(&credential.object_id(), &bytes),
        OldOutcome::NotAnAccountObject
    );
    assert!(old_parse(&bytes).is_none());
}

/// Phase 3's objects keep a release from before them safe (Verification 8
/// of `specs/Vault-Account-Credentials-Migration.md`, extended):
///
/// - a status object a holder sealed `secret_missing` (Q76) is the status
///   object an older release of this model reads: it parses, and the state
///   is not a working one, so no older reader treats the credential as
///   usable;
/// - a credential entry whose family a re-authentication replaced (Q85)
///   keeps every field an older reader merges on; the older merge kept the
///   recorded side's credential fields, so the new family survives when the
///   older device merges its stale write against it;
/// - a `load` report (Q86) is an `other` window that is `ok` and holds no
///   reset: no older availability, held-window or limit rule ever reads it
///   as a limit of the account.
#[test]
fn phase_three_objects_keep_older_releases_safe() {
    let log = TestLog::new("vault_compat_phase_three");
    // A `secret_missing` status.
    let status = CredentialStatus {
        format: CREDENTIAL_STATUS_FORMAT.into(),
        account: StatusAccountRef {
            name: "work-a".into(),
            agent: AgentSoftware::Codex,
        },
        credential_id: "c-0123456789ab".into(),
        device: "dev-custodian".into(),
        custody_since: Utc::now(),
        sequence: 4,
        reported_at: Utc::now(),
        holder_state: HolderStateReport {
            state: "secret_missing".into(),
            since: Utc::now(),
            reason: String::new(),
            last_refresh: None,
            access_expires_at: None,
        },
        plan: None,
        limits: Vec::new(),
        recent_refresh_token_sha256: vec!["cd".repeat(32)],
    };
    let bytes = status.to_bytes().unwrap();
    let read = CredentialStatus::parse(&bytes).expect("an older reader parses it");
    assert_eq!(read.holder_state.state, "secret_missing");
    assert!(!matches!(
        read.holder_state.state.as_str(),
        "ok" | "active" | "refreshing"
    ));

    // A re-authenticated credential merged by an older device against its
    // stale write: the older merge kept the recorded (relay) credential.
    let original = super::entry::tests_support::credential_entry();
    let mut reauthenticated = original.clone();
    reauthenticated.credential.family_sha256 = "ee".repeat(32);
    reauthenticated.credential.minted_at =
        original.credential.minted_at + chrono::Duration::hours(1);
    reauthenticated.entry.revision += 1;
    let older_merge = |recorded: &super::CredentialEntry, _incoming: &super::CredentialEntry| {
        recorded.credential.clone()
    };
    assert_eq!(
        older_merge(&reauthenticated, &original).family_sha256,
        "ee".repeat(32),
        "the new family survives an older device's merge"
    );
    let bytes = reauthenticated.to_bytes().unwrap();
    assert!(
        old_parse(&bytes).is_none(),
        "and it is still no envelope to it"
    );

    // A load report.
    let observed = ah_account_limits::ObservedAccount {
        account_id: "codex:work-a".into(),
        agent: "codex".into(),
        limit_provider: ah_account_limits::LimitProvider::OpenAiChatgpt,
    };
    let now_ms = Utc::now().timestamp_millis();
    let load = ah_account_limits::load_observation(
        &observed,
        "proxy",
        12,
        ah_account_limits::LimitSource::ProxyHeader,
        "remote-proxy",
        now_ms,
    );
    log.append(format!("{:?}", load.values));
    assert!(!ah_account_limits::is_live_limited(&load.values));
    assert!(
        ah_account_limits::latest_held_window(std::slice::from_ref(&load.values), now_ms).is_none()
    );
    assert_eq!(
        load.values.window_kind,
        ah_account_limits::WindowKind::Other
    );
    assert_eq!(load.values.reset_at_ms, None);
}
