// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! REST contract types for session-leadership migration
//! (`specs/Session-Leadership-Migration.md`, the `ah agent command switch-os`
//! surface).
//!
//! Endpoint (Session-Leadership-Migration M1/M2/M3):
//!
//! - `POST /api/v1/sessions/{id}/switch-os`
//!   ← [`SwitchOsRequest`] → [`SwitchOsResponse`]
//!
//! The in-session agent invokes `ah agent command switch-os <os>`, which first
//! force-drains its recorded history to the server and blocks until
//! `acknowledged_seq` covers every frame (the **migration fence**), and only then
//! POSTs this request. `flushed_seq` is that acknowledged high-water-mark: the
//! server refuses to confirm the handoff unless the history it holds reaches it,
//! so a partial flush leaves the session on its current executor.
//!
//! `fence` carries the leader's fenced, **version-controlled** working-tree state
//! so the server can materialize it on the target through the existing
//! content-addressed import + `ah-workspace-delta` apply path. It is optional:
//! without it the server performs the handoff (provision target, retire source,
//! emit the migration event) and reports `materialization: null`.
//!
//! # Account affinity across the migration (`RAR-AREQ6`)
//!
//! A migrated session must keep running on its `associated_account`, because
//! providers partition prompt caches per account
//! (`specs/Session-Leadership-Migration.md` step 6). The server carries the
//! session's [`SwitchOsAccountHandoff`] (its `associated_account`,
//! `associated_provider`, `effective_allowed_accounts` and
//! `history_exposed_repositories`, read from its durable `SessionRecord`) and,
//! **before step 3** (before it confirms and the source agent exits), decides
//! with [`plan_switch_os_account`] whether the target executor can materialize
//! that account through the credential portability model of
//! `specs/Credential-Automation.md` ([`AccountPortability`]). A `HostBound`
//! account fails the migration closed unless the caller passed
//! `--allow-account-switch` ([`SwitchOsRequest::allow_account_switch`]), in
//! which case a permitted alternate is bound and recorded as
//! `SessionAccountSwitched(reason = "executor_migration")`.

use serde::{Deserialize, Serialize};

pub use ah_domain_types::OperatingSystem;
use ah_domain_types::{AccountLineageReason, SessionAccountAffinity};

/// A switch-os handoff request: migrate this session's leader execution to an
/// executor running `target_os`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct SwitchOsRequest {
    /// Target operating system for the session's new leader executor.
    pub target_os: OperatingSystem,

    /// Pin the migration to a specific target executor machine
    /// (`--executor <id>`) instead of letting the server select/provision one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executor: Option<String>,

    /// The executor the leader currently runs on, when the launcher exported it.
    /// The server retires this executor's durable lease after the handoff.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_executor: Option<String>,

    /// The AHR sequence high-water-mark the client flushed and blocked on before
    /// issuing this request. The server confirms the switch only once the
    /// recorded history it holds reaches this sequence.
    pub flushed_seq: u64,

    /// The content-addressed identity (`ah1s:b3:<root>`) of the leader's final
    /// fenced snapshot, when known. Used for the fleet-placement preference
    /// (prefer a host that already holds it) and the teardown snapshot-publish.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fenced_snapshot_id: Option<String>,

    /// The leader's fenced version-controlled working-tree state, so the server
    /// can materialize it on the target and continue the session there. When
    /// absent the server performs the handoff only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fence: Option<SwitchOsFence>,

    /// `--allow-account-switch`: authorize binding a policy-permitted alternate
    /// account on the target executor when the session's `associated_account`
    /// is `HostBound` or otherwise unavailable there, accepting a cold
    /// prompt-cache rebuild. Without it such a migration fails closed before
    /// step 3, leaving the session on its current executor.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allow_account_switch: bool,

    /// The session's account affinity as the caller knows it. The server's
    /// durable `SessionRecord` is authoritative: a handoff that names a
    /// different `associated_account` than the server records is refused
    /// before confirmation. `None` lets the server use its record as is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_handoff: Option<SwitchOsAccountHandoff>,
}

/// The leader's fenced, version-controlled working-tree state, captured at the
/// migration fence. Files outside version control are never carried.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct SwitchOsFence {
    /// The base commit the target's clean clone is checked out at.
    pub base_commit: String,

    /// The VCS-tracked files present at the fence.
    pub files: Vec<SwitchOsFencedFile>,

    /// The layered `ah-workspace-delta` `WorkspaceDelta`
    /// (committed/staged/unstaged/untracked/binary) relative to `base_commit`,
    /// carried verbatim in the same JSON shape `POST /api/v1/delta/apply`
    /// accepts. `null` means the clean clone already equals the fenced tree.
    #[cfg_attr(feature = "utoipa", schema(value_type = Object))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delta: Option<serde_json::Value>,
}

/// One VCS-tracked file captured at the migration fence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct SwitchOsFencedFile {
    /// Repo-relative path of the tracked file (POSIX separators).
    pub path: String,

    /// The file's content at the fence, base64 (standard alphabet, padded).
    pub content_base64: String,

    /// Whether the executable bit is set (preserved across the OS boundary).
    #[serde(default)]
    pub executable: bool,
}

/// The outcome of a completed switch-os handoff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct SwitchOsResponse {
    /// The session whose leader migrated.
    pub session_id: String,

    /// The source executor id, when it was known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_executor: Option<String>,

    /// The target OS the new leader runs on.
    pub target_os: OperatingSystem,

    /// The enrolled target executor the new leader runs on.
    pub target_executor: String,

    /// The flushed sequence high-water-mark the server held when it confirmed.
    pub flushed_seq: u64,

    /// The durable lease id minted for the target executor.
    pub target_lease_id: String,

    /// The source lease id that was retired, when the source was lease-backed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retired_source_lease_id: Option<String>,

    /// The fleet host the server preferred because it already held the fenced
    /// snapshot (a synced follower's host), when one was found.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_host: Option<String>,

    /// Blobs the previous leader's final fenced snapshot published into the
    /// content-addressed store during teardown.
    pub published_blobs: usize,

    /// Evidence of the content-addressed working-tree materialization on the
    /// target. `null` when the request carried no `fence`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub materialization: Option<SwitchOsMaterialization>,

    /// Whether the session was resumed on the target executor (a new leader
    /// process was launched under the same session id with the agent's resume
    /// flag).
    pub continued: bool,

    /// The account the session continues on at the target executor and how it
    /// is materialized there. `null` when the session has no bound account.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_account: Option<SwitchOsTargetAccount>,
}

/// A session's **account handoff**: its account and provider, its effective
/// allowed providers and accounts, and its exposure record. The session's
/// recording carries it ([`crate::SessionEvent::SessionAccountHandoff`]), a
/// `switch-os` target binds the one the flushed recording carries, and a seed
/// takes it from the recording it imports (`specs/Credentials-Management.md`
/// § Durable Persistence and Lifecycle Preservation, item 3;
/// `specs/Persistent-Agents.md` § Seeding a session).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct SwitchOsAccountHandoff {
    /// The account the session is bound to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub associated_account: Option<String>,
    /// Its upstream provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub associated_provider: Option<String>,
    /// $\text{EffectiveProviders}(S)$, or `null` when unrestricted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_allowed_providers: Option<Vec<String>>,
    /// $\text{EffectiveAccounts}(S)$, or `null` when unrestricted. An
    /// `--allow-account-switch` alternate is chosen strictly within it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_allowed_accounts: Option<Vec<String>>,
    /// $\text{GovernedRepos}(S)$: the repositories whose code is in the
    /// session's transcript, which the target continues to be governed by.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub history_exposed_repositories: Vec<String>,
    /// SDS7: the data sources whose content is in the session's transcript,
    /// with the LLM governance each imposed; an `--allow-account-switch`
    /// alternate must satisfy every one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[cfg_attr(feature = "utoipa", schema(value_type = Vec<Object>))]
    pub governing_data_sources: Vec<ah_domain_types::DataSourceGovernance>,
    /// The workspace facts of the session's launch, recorded beside the
    /// exposure set (`repositories`, the repositories the workspace includes;
    /// `view_is_subset`, whether the session's view is a subset of it). They
    /// do not decide which accounts may take the session over, and a fork or
    /// seed does not inherit them: its own launch records its facts. Absent
    /// from a handoff written before they were recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "utoipa", schema(value_type = Option<Object>))]
    pub workspace_facts: Option<ah_domain_types::WorkspaceFacts>,
}

impl SwitchOsAccountHandoff {
    /// The handoff for a session's persisted affinity.
    pub fn from_affinity(affinity: &SessionAccountAffinity) -> Self {
        Self {
            associated_account: affinity.associated_account.clone(),
            associated_provider: affinity.associated_provider.clone(),
            effective_allowed_providers: affinity.effective_allowed_providers.clone(),
            effective_allowed_accounts: affinity.effective_allowed_accounts.clone(),
            history_exposed_repositories: affinity.history_exposed_repositories.clone(),
            governing_data_sources: affinity.governing_data_sources.clone(),
            workspace_facts: affinity.workspace_facts.clone(),
        }
    }

    /// The handoff as a [`SessionAccountAffinity`] (without lineage), so its
    /// `permits` check is the one every other affinity path uses, and a seed
    /// inherits it as a fork inherits its parent's affinity (the exposure set,
    /// not the workspace facts, which
    /// [`SessionAccountAffinity::inherited_by_fork`] leaves to the child's
    /// own launch).
    pub fn policy(&self) -> SessionAccountAffinity {
        SessionAccountAffinity {
            associated_account: self.associated_account.clone(),
            associated_provider: self.associated_provider.clone(),
            account_lineage: Vec::new(),
            effective_allowed_providers: self.effective_allowed_providers.clone(),
            effective_allowed_accounts: self.effective_allowed_accounts.clone(),
            history_exposed_repositories: self.history_exposed_repositories.clone(),
            governing_data_sources: self.governing_data_sources.clone(),
            workspace_facts: self.workspace_facts.clone(),
        }
    }
}

/// How an account's credential can reach another executor, per the
/// portability model of `specs/Credential-Automation.md` (§ Credential Kinds
/// and Multi-Executor Sync Strategy).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum AccountPortability {
    /// A static API key: one shared vault object synced fleet-wide.
    StaticKey,
    /// A long-lived issued token (Claude `setup-token`, `CURSOR_API_KEY`, ...):
    /// one shared vault object synced fleet-wide, no per-executor lineage.
    LongLivedIssuedToken,
    /// A `Migratable` browser `SessionBundle`, sealed in the vault and injected
    /// on the target executor.
    MigratableSessionBundle,
    /// A rotating OAuth token for which the target executor holds its own
    /// enrolled lineage, so the target activates that lineage instead of
    /// racing the source's refresh-token rotation.
    TargetExecutorLineage,
    /// The credential cannot leave the source host: a rotating token without a
    /// target lineage, a device-bound browser session, or a credential whose
    /// portability could not be established (treated conservatively).
    HostBound,
}

impl AccountPortability {
    /// `true` when the target executor can materialize the credential.
    pub fn materializable_on_target(self) -> bool {
        !matches!(self, Self::HostBound)
    }

    /// The stable wire spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::StaticKey => "static_key",
            Self::LongLivedIssuedToken => "long_lived_issued_token",
            Self::MigratableSessionBundle => "migratable_session_bundle",
            Self::TargetExecutorLineage => "target_executor_lineage",
            Self::HostBound => "host_bound",
        }
    }
}

/// One account the target executor could run the session on, as the server's
/// portability resolver classified it. The candidate list is in preference
/// order (the session's `preferred-accounts` first).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetAccountCandidate {
    /// The account label.
    pub account: String,
    /// Its upstream provider, when known.
    pub provider: Option<String>,
    /// How its credential reaches the target.
    pub portability: AccountPortability,
    /// `false` when the account is inactive, expired or failing
    /// authentication, so it must not be bound.
    pub healthy: bool,
}

/// The account a migrated session continues on at the target executor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct SwitchOsTargetAccount {
    /// The bound account.
    pub account: String,
    /// Its upstream provider, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// How the target materializes it.
    pub portability: AccountPortability,
    /// The previous account when an `--allow-account-switch` migration bound
    /// an alternate; `null` when the associated account was preserved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub switched_from: Option<String>,
}

/// The steps of the migration flow (`specs/Session-Leadership-Migration.md`
/// § Migration Flow), so a refusal can state which step it stopped at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SwitchOsStep {
    /// 1. Flush AHR to the server (block until acked).
    FlushHistory = 1,
    /// 2. Request the switch (validation, policy, account plan).
    RequestSwitch = 2,
    /// 3. Server confirms; local agent exits.
    ConfirmAndExitSource = 3,
    /// 4. Provision/select the target executor.
    ProvisionTarget = 4,
    /// 5. Materialize the working tree.
    MaterializeWorkingTree = 5,
    /// 6. Continue the session.
    ContinueSession = 6,
    /// 7. Emit the handoff event.
    EmitHandoffEvent = 7,
}

impl SwitchOsStep {
    /// The step's number in the documented flow.
    pub fn number(self) -> u8 {
        self as u8
    }
}

/// The decision [`plan_switch_os_account`] makes before step 3.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwitchOsAccountPlan {
    /// The handoff the target continues with: the input handoff, with
    /// `associated_account` / `associated_provider` replaced when an alternate
    /// was bound.
    pub handoff: SwitchOsAccountHandoff,
    /// The account the target binds; `None` for a session without one.
    pub target: Option<SwitchOsTargetAccount>,
}

impl SwitchOsAccountPlan {
    /// `true` when the migration rebinds the session to another account.
    pub fn switches_account(&self) -> bool {
        self.target.as_ref().is_some_and(|target| target.switched_from.is_some())
    }

    /// The `SessionAccountSwitched(reason = "executor_migration")` event the
    /// server records when the plan binds an alternate, else `None`.
    pub fn account_switched_event(&self, timestamp: u64) -> Option<crate::types::SessionEvent> {
        let target = self.target.as_ref()?;
        let from = target.switched_from.as_deref()?;
        Some(crate::types::SessionEvent::session_account_switched(
            Some(from),
            target.account.clone(),
            target.provider.as_deref(),
            AccountLineageReason::ExecutorMigration,
            timestamp,
        ))
    }

    /// The attributes the server stamps on the target executor's durable
    /// `session_instance` lease: the target OS and the account the new leader
    /// is bound to, with its portability, so the lease records which account
    /// the target was provisioned for.
    pub fn target_lease_attributes(&self, target_os: OperatingSystem) -> serde_json::Value {
        let mut attributes = serde_json::Map::new();
        attributes.insert(
            "switch_os_target_os".to_string(),
            serde_json::Value::String(os_wire_name(target_os).to_string()),
        );
        if let Some(target) = &self.target {
            attributes.insert(
                "associated_account".to_string(),
                serde_json::Value::String(target.account.clone()),
            );
            if let Some(provider) = &target.provider {
                attributes.insert(
                    "associated_provider".to_string(),
                    serde_json::Value::String(provider.clone()),
                );
            }
            attributes.insert(
                "account_portability".to_string(),
                serde_json::Value::String(target.portability.as_str().to_string()),
            );
            if let Some(from) = &target.switched_from {
                attributes.insert(
                    "account_switched_from".to_string(),
                    serde_json::Value::String(from.clone()),
                );
            }
        }
        serde_json::Value::Object(attributes)
    }
}

/// The wire spelling of an [`OperatingSystem`] (`linux` / `macos` / `windows`).
pub fn os_wire_name(os: OperatingSystem) -> &'static str {
    match os {
        OperatingSystem::Linux => "linux",
        OperatingSystem::Macos => "macos",
        OperatingSystem::Windows => "windows",
    }
}

/// Why a `switch-os` migration was refused before step 3 for its account.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SwitchOsAccountPlanError {
    /// The target executor cannot materialize the session's
    /// `associated_account` and `--allow-account-switch` was not passed.
    #[error(
        "switch-os refused before confirmation: the target executor cannot materialize the \
         session's associated account '{account}' ({}); pass --allow-account-switch to bind a \
         permitted alternate and accept a cold prompt-cache rebuild",
        portability.map_or("not available on the target", AccountPortability::as_str)
    )]
    AccountNotMaterializable {
        /// The session's associated account.
        account: String,
        /// Its portability, or `None` when the account is unknown (deleted)
        /// or unhealthy on the target.
        portability: Option<AccountPortability>,
    },
    /// `--allow-account-switch` was passed but no other account permitted by
    /// the session's repository LLM policy can be materialized on the target.
    #[error(
        "switch-os refused before confirmation: '{account}' cannot be materialized on the \
         target executor and no other account permitted by the session's repository LLM \
         policy ({}) can be",
        permitted.as_ref().map_or_else(|| "unrestricted".to_string(), |p| p.join(", "))
    )]
    NoPermittedAlternate {
        /// The session's associated account.
        account: String,
        /// $\text{EffectiveAccounts}(S)$, `None` when unrestricted.
        permitted: Option<Vec<String>>,
    },
    /// The caller's handoff names a different account than the server's
    /// durable record.
    #[error(
        "switch-os refused before confirmation: the request names associated account \
         '{requested}' but the session is bound to '{}'",
        recorded.as_deref().unwrap_or("no account")
    )]
    HandoffMismatch {
        /// The account the request named.
        requested: String,
        /// The account the server records.
        recorded: Option<String>,
    },
}

impl SwitchOsAccountPlanError {
    /// The migration step the refusal happened at: always step 2, so the
    /// session is never confirmed (step 3) and the source agent never exits.
    pub fn refused_at_step(&self) -> SwitchOsStep {
        SwitchOsStep::RequestSwitch
    }
}

/// Decide, **before step 3**, which account the migrated session continues on
/// at the target executor (`RAR-AREQ6`).
///
/// - A session with no `associated_account` carries no account (`target:
///   None`).
/// - When the associated account is a healthy candidate whose credential the
///   target can materialize ([`AccountPortability::materializable_on_target`]),
///   it is preserved.
/// - Otherwise (it is `HostBound`, unknown on the target or unhealthy) the
///   migration fails closed with
///   [`SwitchOsAccountPlanError::AccountNotMaterializable`] unless
///   `allow_account_switch`, in which case the first candidate (in the given
///   preference order) that is healthy, materializable and permitted by the
///   handoff's `effective_allowed_providers` / `effective_allowed_accounts` is
///   bound, or [`SwitchOsAccountPlanError::NoPermittedAlternate`] when none is.
///
/// `recorded` is the server's handoff (from the durable `SessionRecord`);
/// `requested` is what the caller sent, which must agree on the account.
pub fn plan_switch_os_account(
    recorded: &SwitchOsAccountHandoff,
    requested: Option<&SwitchOsAccountHandoff>,
    candidates: &[TargetAccountCandidate],
    allow_account_switch: bool,
) -> Result<SwitchOsAccountPlan, SwitchOsAccountPlanError> {
    if let Some(requested_account) = requested.and_then(|r| r.associated_account.as_ref()) {
        if recorded.associated_account.as_ref() != Some(requested_account) {
            return Err(SwitchOsAccountPlanError::HandoffMismatch {
                requested: requested_account.clone(),
                recorded: recorded.associated_account.clone(),
            });
        }
    }
    let Some(account) = recorded.associated_account.clone() else {
        return Ok(SwitchOsAccountPlan {
            handoff: recorded.clone(),
            target: None,
        });
    };

    let current = candidates.iter().find(|candidate| candidate.account == account);
    if let Some(candidate) =
        current.filter(|c| c.healthy && c.portability.materializable_on_target())
    {
        return Ok(SwitchOsAccountPlan {
            handoff: recorded.clone(),
            target: Some(SwitchOsTargetAccount {
                account,
                provider: candidate
                    .provider
                    .clone()
                    .or_else(|| recorded.associated_provider.clone()),
                portability: candidate.portability,
                switched_from: None,
            }),
        });
    }

    if !allow_account_switch {
        return Err(SwitchOsAccountPlanError::AccountNotMaterializable {
            account,
            portability: current.filter(|c| c.healthy).map(|c| c.portability),
        });
    }

    let policy = recorded.policy();
    let alternate = candidates.iter().find(|candidate| {
        candidate.account != account
            && candidate.healthy
            && candidate.portability.materializable_on_target()
            && policy.permits(&candidate.account, candidate.provider.as_deref())
    });
    let Some(alternate) = alternate else {
        return Err(SwitchOsAccountPlanError::NoPermittedAlternate {
            account,
            permitted: recorded.effective_allowed_accounts.clone(),
        });
    };
    let mut handoff = recorded.clone();
    handoff.associated_account = Some(alternate.account.clone());
    handoff.associated_provider = alternate.provider.clone();
    Ok(SwitchOsAccountPlan {
        handoff,
        target: Some(SwitchOsTargetAccount {
            account: alternate.account.clone(),
            provider: alternate.provider.clone(),
            portability: alternate.portability,
            switched_from: Some(account),
        }),
    })
}

/// Evidence that the target's working tree was materialized content-addressed,
/// so a caller can see the presence-skip actually happened.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct SwitchOsMaterialization {
    /// The content-addressed snapshot identity that was materialized.
    pub snapshot_id: String,

    /// Absolute path of the materialized working tree on the target.
    pub workspace_path: String,

    /// Tracked-file blobs already present locally (`has_blob` hit), not fetched.
    pub local_hit_blobs: usize,

    /// Blobs fetched across the cross-host transport because they were missing.
    pub fetched_blobs: usize,

    /// Fetched blobs whose bytes were verified against their BLAKE3 hash.
    pub verified_blobs: usize,

    /// Tracked files materialized into the target working tree.
    pub files_materialized: usize,

    /// `ah-workspace-delta` layers applied on top of the clean clone.
    pub delta_layers_applied: usize,

    /// Untracked files written by the delta apply.
    pub delta_untracked_written: usize,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_round_trips_with_only_the_required_fields() {
        let json = serde_json::json!({ "target_os": "windows", "flushed_seq": 17 });
        let request: SwitchOsRequest = serde_json::from_value(json).expect("minimal request");
        assert_eq!(request.target_os, OperatingSystem::Windows);
        assert_eq!(request.flushed_seq, 17);
        assert!(request.executor.is_none());
        assert!(request.fence.is_none());

        // Optional fields are omitted on the wire, not serialized as null.
        let encoded = serde_json::to_value(&request).expect("serialize");
        assert_eq!(
            encoded,
            serde_json::json!({ "target_os": "windows", "flushed_seq": 17 })
        );
    }

    #[test]
    fn fence_round_trips_with_base64_content_and_an_opaque_delta() {
        let fence = SwitchOsFence {
            base_commit: "abc123".into(),
            files: vec![SwitchOsFencedFile {
                path: "src/lib.rs".into(),
                content_base64: "aGk=".into(),
                executable: true,
            }],
            delta: Some(serde_json::json!({ "ancestor_commit": "abc123" })),
        };
        let encoded = serde_json::to_value(&fence).expect("serialize fence");
        let decoded: SwitchOsFence = serde_json::from_value(encoded).expect("deserialize fence");
        assert_eq!(decoded, fence);
    }

    /// The session the migration verification moves: bound to `corp-account-a`
    /// (Anthropic), permitted `corp-account-a` / `corp-account-b` by its
    /// governed repositories, with `repo-company-a` in its transcript.
    fn corp_session_handoff() -> SwitchOsAccountHandoff {
        let mut affinity = SessionAccountAffinity {
            effective_allowed_providers: Some(vec!["anthropic".into()]),
            effective_allowed_accounts: Some(vec![
                "corp-account-a".into(),
                "corp-account-b".into(),
            ]),
            history_exposed_repositories: vec!["repo-company-a".into()],
            ..Default::default()
        };
        affinity.bind(
            "corp-account-a",
            Some("anthropic".into()),
            AccountLineageReason::Initial,
            1_000,
        );
        SwitchOsAccountHandoff::from_affinity(&affinity)
    }

    fn candidate(account: &str, portability: AccountPortability) -> TargetAccountCandidate {
        TargetAccountCandidate {
            account: account.into(),
            provider: Some("anthropic".into()),
            portability,
            healthy: true,
        }
    }

    /// SDS7: a `switch-os` handoff carries the session's data-source governing
    /// set on the wire, and an `--allow-account-switch` alternate must satisfy
    /// it. The session read a source allowed only for `corp-account-a`; its
    /// host-bound account cannot move, and `corp-account-b`, which its
    /// repositories permit, is refused because of the source. Without the
    /// read (the negative control) the same plan switches to
    /// `corp-account-b`.
    #[test]
    fn test_switch_os_handoff_carries_the_data_source_governing_set() {
        let source = ah_domain_types::DataSourceGovernance {
            source: "llm-chat-history".into(),
            allowed_providers: None,
            allowed_accounts: Some(vec!["claude:corp-account-a".into()]),
        };
        let mut affinity = corp_session_handoff().policy();
        affinity.govern_data_source(source.clone()).expect("the session may read it");
        let handoff = SwitchOsAccountHandoff::from_affinity(&affinity);

        let wire = serde_json::to_value(&handoff).expect("serialize handoff");
        assert_eq!(
            wire["governing_data_sources"],
            serde_json::json!([{
                "source": "llm-chat-history",
                "allowed_accounts": ["claude:corp-account-a"]
            }])
        );
        let decoded: SwitchOsAccountHandoff =
            serde_json::from_value(wire).expect("deserialize handoff");
        assert_eq!(decoded.governing_data_sources, vec![source]);
        assert_eq!(
            decoded.policy().governing_data_sources,
            decoded.governing_data_sources
        );

        let candidates = [
            candidate("corp-account-a", AccountPortability::HostBound),
            candidate("corp-account-b", AccountPortability::LongLivedIssuedToken),
        ];
        let refused = plan_switch_os_account(&decoded, None, &candidates, true)
            .expect_err("no alternate satisfies the source");
        assert!(
            matches!(
                refused,
                SwitchOsAccountPlanError::NoPermittedAlternate { .. }
            ),
            "{refused:?}"
        );

        let unread = corp_session_handoff();
        let plan = plan_switch_os_account(&unread, None, &candidates, true)
            .expect("without the read the alternate is permitted");
        assert_eq!(
            plan.handoff.associated_account.as_deref(),
            Some("corp-account-b")
        );
    }

    #[test]
    fn test_switch_os_leadership_migration_preserves_associated_account_and_portability() {
        let handoff = corp_session_handoff();

        // The handoff contract carries all four affinity fields on the wire,
        // together with `--allow-account-switch`.
        let request = SwitchOsRequest {
            target_os: OperatingSystem::Linux,
            executor: None,
            source_executor: Some("exec-mac".into()),
            flushed_seq: 42,
            fenced_snapshot_id: None,
            fence: None,
            allow_account_switch: false,
            account_handoff: Some(handoff.clone()),
        };
        let wire = serde_json::to_value(&request).expect("serialize request");
        let carried = &wire["account_handoff"];
        assert_eq!(carried["associated_account"], "corp-account-a");
        assert_eq!(carried["associated_provider"], "anthropic");
        assert_eq!(
            carried["effective_allowed_accounts"],
            serde_json::json!(["corp-account-a", "corp-account-b"])
        );
        assert_eq!(
            carried["history_exposed_repositories"],
            serde_json::json!(["repo-company-a"])
        );
        assert!(
            wire.get("allow_account_switch").is_none(),
            "a false flag stays off the wire"
        );
        let decoded: SwitchOsRequest = serde_json::from_value(wire).expect("deserialize request");
        assert_eq!(decoded, request);

        // (1) A Migratable credential (a vault-synced long-lived issued token,
        // or a Migratable SessionBundle) is materialized on the target: the
        // associated account is preserved on the target lease, even though a
        // permitted alternate is available, and no switch is recorded.
        for portability in [
            AccountPortability::LongLivedIssuedToken,
            AccountPortability::MigratableSessionBundle,
            AccountPortability::TargetExecutorLineage,
        ] {
            let candidates = [
                candidate("corp-account-b", AccountPortability::LongLivedIssuedToken),
                candidate("corp-account-a", portability),
            ];
            let plan = plan_switch_os_account(&handoff, Some(&handoff), &candidates, false)
                .expect("a materializable associated account migrates");
            let target = plan.target.as_ref().expect("the session has an account");
            assert_eq!(target.account, "corp-account-a");
            assert_eq!(target.portability, portability);
            assert_eq!(target.switched_from, None);
            assert!(!plan.switches_account());
            assert_eq!(plan.account_switched_event(7), None);
            assert_eq!(
                plan.handoff.associated_account.as_deref(),
                Some("corp-account-a")
            );
            assert_eq!(
                plan.handoff.history_exposed_repositories,
                vec!["repo-company-a".to_string()]
            );
            let lease = plan.target_lease_attributes(OperatingSystem::Linux);
            assert_eq!(lease["associated_account"], "corp-account-a");
            assert_eq!(lease["associated_provider"], "anthropic");
            assert_eq!(lease["account_portability"], portability.as_str());
            assert_eq!(lease["switch_os_target_os"], "linux");
            assert!(lease.get("account_switched_from").is_none());
        }

        // (2) A HostBound credential without --allow-account-switch fails
        // closed at step 2, i.e. before the server confirms and the source
        // agent exits (step 3).
        let host_bound = [
            candidate("corp-account-a", AccountPortability::HostBound),
            candidate("corp-account-b", AccountPortability::LongLivedIssuedToken),
        ];
        let refused = plan_switch_os_account(&handoff, None, &host_bound, false)
            .expect_err("a HostBound account must not migrate silently");
        assert_eq!(
            refused,
            SwitchOsAccountPlanError::AccountNotMaterializable {
                account: "corp-account-a".into(),
                portability: Some(AccountPortability::HostBound),
            }
        );
        assert!(refused.refused_at_step() < SwitchOsStep::ConfirmAndExitSource);
        assert_eq!(refused.refused_at_step().number(), 2);
        assert!(refused.to_string().contains("--allow-account-switch"));
        // An account the target does not know at all (deleted from the
        // registry) is refused the same way.
        let missing = [candidate(
            "corp-account-b",
            AccountPortability::LongLivedIssuedToken,
        )];
        assert!(matches!(
            plan_switch_os_account(&handoff, None, &missing, false),
            Err(SwitchOsAccountPlanError::AccountNotMaterializable {
                portability: None,
                ..
            })
        ));

        // Negative control: with --allow-account-switch the HostBound account
        // is replaced by the permitted, materializable corp-account-b — never
        // by a healthier account the repository policy forbids — and the
        // switch is recorded as SessionAccountSwitched(executor_migration).
        let with_forbidden = [
            candidate("personal-account", AccountPortability::StaticKey),
            candidate("corp-account-a", AccountPortability::HostBound),
            candidate("corp-account-b", AccountPortability::LongLivedIssuedToken),
        ];
        let plan = plan_switch_os_account(&handoff, Some(&handoff), &with_forbidden, true)
            .expect("a permitted alternate exists");
        let target = plan.target.as_ref().expect("bound");
        assert_eq!(target.account, "corp-account-b");
        assert_eq!(target.switched_from.as_deref(), Some("corp-account-a"));
        assert!(plan.switches_account());
        assert_eq!(
            plan.handoff.associated_account.as_deref(),
            Some("corp-account-b")
        );
        let lease = plan.target_lease_attributes(OperatingSystem::Linux);
        assert_eq!(lease["associated_account"], "corp-account-b");
        assert_eq!(lease["account_switched_from"], "corp-account-a");
        let event = plan.account_switched_event(99).expect("switch recorded");
        assert_eq!(
            event.account_event(),
            Some(
                ah_domain_types::SessionAccountEvent::SessionAccountSwitched {
                    from_account: Some("corp-account-a".into()),
                    to_account: "corp-account-b".into(),
                    provider: Some("anthropic".into()),
                    reason: AccountLineageReason::ExecutorMigration,
                }
            )
        );
        let wire = serde_json::to_value(&event).expect("serialize event");
        assert_eq!(wire["type"], "session_account_switched");
        assert_eq!(wire["reason"], "executor_migration");

        // ... and when only the forbidden account could be materialized, the
        // flag does not widen the policy: the migration is refused.
        let only_forbidden = [
            candidate("personal-account", AccountPortability::StaticKey),
            candidate("corp-account-a", AccountPortability::HostBound),
        ];
        assert!(matches!(
            plan_switch_os_account(&handoff, None, &only_forbidden, true),
            Err(SwitchOsAccountPlanError::NoPermittedAlternate { .. })
        ));

        // A request naming another account than the server records is refused.
        let mut forged = handoff.clone();
        forged.associated_account = Some("personal-account".into());
        assert!(matches!(
            plan_switch_os_account(&handoff, Some(&forged), &with_forbidden, true),
            Err(SwitchOsAccountPlanError::HandoffMismatch { .. })
        ));
    }
}
