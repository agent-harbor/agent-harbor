// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SQLite database management for local Agent Harbor state.
//!
//! This crate provides persistent storage for tasks, sessions, agent recordings,
//! and other local state using SQLite as the backing database.

pub mod account_limit_changes;
pub mod account_limits;
pub mod account_standings;
pub mod active_team;
pub mod admission;
pub mod approval_front_ends;
pub mod binding_budgets;
pub mod branch_workspaces;
pub mod cache_gap_samples;
pub mod captcha_ledger;
pub mod chat_history;
pub mod chat_history_keys;
pub mod chat_history_lock;
pub mod chat_install_resolvers;
pub mod claude_reset_claims;
pub mod cloud_launcher;
pub mod cloud_session_watch;
pub mod cloud_sessions;
pub mod command_journal;
pub mod commands;
pub mod compaction_events;
pub mod config_files;
pub mod config_fragments;
pub mod connection;
pub mod connector_proposals;
pub mod conversation_dispatches;
pub mod coordination_mode;
pub mod crash_recovery;
pub mod credential_pool_claims;
pub mod daemon_channels;
pub mod daemon_db_conversion;
pub mod daemon_db_key;
pub mod db_status;
pub mod db_time;
pub mod delegated_agents;
pub mod dialect;
pub mod direct_sessions;
pub mod email_agent_messages;
pub mod email_outbound;
pub mod email_suppressions;
pub mod email_threads;
pub mod enrollment;
pub mod event_spool;
pub mod execution_contracts;
pub mod execution_profiles;
pub mod executor_credential_grants;
pub mod executor_epoch;
pub mod executor_features;
pub mod executor_gateways;
pub mod executor_policy;
pub mod executor_session_routes;
pub mod executor_team_authorizations;
pub mod extension_owner_grants;
/// Extension setup plans and their operation records (VA-I4).
pub mod extension_setup;
pub mod fleet_balance_history;
pub mod fleet_remedies;
pub mod fork_sessions;
pub mod group_commit;
pub mod history;
pub mod hook_consent;
pub mod hosted_executor_assignments;
pub mod image_gc_reconciliation;
pub mod imported_sessions;
pub mod inbound_email_nonces;
pub mod inbound_login_mailbox_owners;
pub mod inbound_login_mailboxes;
/// Inbound agent policies (Inbound-Agent-Policies M0).
pub mod inbound_policies;
pub mod inbox_cursors;
pub mod instance_leases;
pub mod llm_proxy;
pub mod llm_proxy_usage_bindings;
pub mod llm_proxy_usage_records;
pub mod manager_item_evaluations;
pub mod manager_session_installers;
pub mod migrations;
pub mod models;
pub mod operations;
pub mod org_cell_directory;
pub mod pending_drafts;
pub mod person_passkeys;
pub mod placement;
pub mod policy_decision_log;
pub mod prompt_snapshots;
pub mod quarantine;
pub mod rate_limit_parking;
pub mod recording_generations;
pub mod recording_summaries;
pub mod repository_fetcher;
pub mod resource_intents;
pub mod restore_barriers;
pub mod safety_action_store;
pub mod scheduled_tasks;
pub mod schema;
pub mod secret_file;
pub mod session_connector_records;
pub mod session_delivery_operations;
pub mod session_events;
pub mod session_fence;
pub mod session_git_state;
pub mod session_handles;
pub mod session_obligations;
pub mod session_owners;
pub mod session_parentage;
pub mod session_responsibilities;
pub mod session_suggestions;
pub mod session_wait_state;
pub mod session_workspace_cleanups;
pub mod shard_coordinator;
pub mod shards;
pub mod share_grants;
pub mod singleton_leases;
pub mod spend_admission_lock;
pub mod spend_ledger;
pub mod sqlcipher;
pub mod starting_point_selection;
pub mod task_operations;
pub mod task_wait_events;
pub mod team_members;
pub mod team_membership;
pub mod telemetry_badges;
pub mod tenant;
/// The per-test log helper of the integration tests, shared with the unit
/// tests (`tests/support/test_log.rs`).
#[cfg(test)]
#[path = "../tests/support/test_log.rs"]
mod test_log;
pub mod vault_storage;
pub mod vcs_activity;
pub mod vm_lifecycle;
pub mod voice_call_records;
/// The voice endpoint registry (Voice-Apps.md § Pairing and signed requests).
pub mod voice_endpoints;
pub mod webui_sessions;
pub mod workflow_runs;
pub mod workspace_breakers;
pub mod workspace_catalog;
pub mod workspace_feed;
pub mod workspace_references;

/// The log target of the hub's performance lines (`ah_hub_metrics::PERF_TARGET`;
/// this crate does not depend on that one).
pub const PERF_TARGET: &str = "ah_hub_perf";

/// Report what an error of `sqlx` says about the hub's health: a pool acquire
/// timeout (`PoolTimedOut`) is logged at WARN under [`PERF_TARGET`] with
/// `event = "pool_acquire_timeout"`, which the subscriber's metrics layer
/// counts as `ah_hub_db_pool_acquire_timeouts_total` (HHP-M1). `sqlx` names
/// no pool in the error, so the pool is not known here.
pub fn note_sqlx_error(error: &sqlx::Error) {
    if matches!(error, sqlx::Error::PoolTimedOut) {
        tracing::warn!(
            target: PERF_TARGET,
            event = "pool_acquire_timeout",
            "timed out waiting for a pooled database connection"
        );
    }
}

impl From<sqlx::Error> for Error {
    fn from(error: sqlx::Error) -> Self {
        note_sqlx_error(&error);
        Error::Database(error)
    }
}

/// Result type for database operations.
pub type Result<T> = std::result::Result<T, Error>;

/// Error type for database operations.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Built from a `sqlx::Error` through `From`, which reports a pool
    /// acquire timeout ([`note_sqlx_error`]).
    #[error("Database error: {0}")]
    Database(sqlx::Error),

    #[error("Migration error: {message}")]
    Migration { message: String },

    #[error("Serialization error: {0}")]
    Serde(#[from] serde_json::Error),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("Generic database error: {0}")]
    Generic(String),

    /// The row's current state refuses this write — decided by the write's own
    /// predicate, so it holds even when the caller checked the row first and
    /// the state changed in between (for example an answer to a feedback
    /// request that expired, was withdrawn or was answered meanwhile). The
    /// write changed nothing; callers map it to a conflict, not a failure.
    #[error("Conflict: {0}")]
    Conflict(String),
    /// A member transaction was refused because the user no longer holds an
    /// active membership of an active organization (FSA12, manager decision
    /// 2026-11-17: the member transaction re-checks membership as the vault's
    /// transaction does).
    #[error("tenant membership is no longer active")]
    MembershipInactive,

    /// SDS7: the session's data-source governing set refuses the write (a
    /// data-source read or an account binding outside a source's allowed
    /// set; `disjoint-data-source-policy`). Nothing was written.
    #[error("{0}")]
    DataSourcePolicy(ah_domain_types::DisjointDataSourcePolicy),

    /// SDS3: the SQLite file is not plaintext (it is a SQLCipher file, the
    /// daemon's encrypted `daemon.sqlite`) and the open has no key for it: the
    /// process holds none, and could not load the daemon key
    /// (`daemon_db_key::key_for_open`): it runs in an agent's sandbox, the
    /// file is not a daemon database, or the keystore did not give the key.
    /// Nothing was opened, created or changed
    /// (`specs/Encrypted-Chat-History-Database.md` § "Who loads the daemon
    /// key").
    #[error(
        "{} is encrypted and the daemon key could not be loaded: {reason}",
        path.display()
    )]
    EncryptedWithoutKey {
        /// The file the open refused.
        path: std::path::PathBuf,
        /// Why no key could be loaded. Never contains key material.
        reason: String,
    },

    /// SDS-AREQ14: an open with a key found the existing SQLite file still
    /// plaintext. No open converts an existing file to encryption at rest;
    /// that is the gated, operator-run step
    /// ([`daemon_db_conversion::convert_database`], `ah server
    /// encrypt-database`). Nothing was opened or changed
    /// (`specs/Encrypted-Chat-History-Database.md` § "Converting an existing
    /// database is a gated step").
    #[error(
        "{} is plaintext; an open never converts it (it is converted only by `ah server \
         encrypt-database`, run by an operator with a verified backup and a key escrow)",
        path.display()
    )]
    PlaintextNotConverted {
        /// The file left plaintext.
        path: std::path::PathBuf,
    },

    /// Session-Handles.md SH-AREQ5: the name is held by another live session
    /// of the same scope, and the claim did not ask to take it over. Nothing
    /// was written.
    #[error(
        "session name {name} is held by live session {holder_session_id}; pass --replace to take it over"
    )]
    SessionNameHeld {
        /// The name asked for.
        name: String,
        /// The live session holding it.
        holder_session_id: String,
    },

    /// CLD-AREQ1: two copies of a cloud session's record hold different
    /// values of one launch fact. The merge names the session and the field,
    /// and nothing was written (`cloud_sessions::CloudSessionStore`).
    #[error("{0}")]
    CloudSessionConflict(ah_domain_types::cloud_session::MergeConflict),

    /// CLD-AREQ1: a cloud session record that may not be stored (an invalid
    /// session id, a field that is not one short line, secret-looking text).
    /// Nothing was written.
    #[error("{0}")]
    CloudSessionInvalid(ah_domain_types::cloud_session::InvalidRecord),

    /// CLD-M3: a preflight record or usage reading that may not be stored
    /// (an invalid account label, a field that is not one short line,
    /// secret-looking text). Nothing was written
    /// (`cloud_launcher::CloudAccountRecordStore`).
    #[error("{0}")]
    CloudAccountInvalid(ah_domain_types::cloud_account::InvalidAccountRecord),
}

impl Error {
    /// Create a new migration error.
    pub fn migration<S: Into<String>>(message: S) -> Self {
        Self::Migration {
            message: message.into(),
        }
    }

    /// Create a new generic database error.
    pub fn generic<S: Into<String>>(message: S) -> Self {
        Self::Generic(message.into())
    }

    /// Whether this is SQLite finding the database busy: `SQLITE_BUSY` (5)
    /// with its extended codes, among them `SQLITE_BUSY_SNAPSHOT` (517) and
    /// `SQLITE_BUSY_TIMEOUT` (773), which a later attempt of the same
    /// operation can outlast (<https://www.sqlite.org/rescode.html#busy>).
    /// Nothing else is: not `SQLITE_LOCKED` (a conflict inside one
    /// connection), and no PostgreSQL error, whose SQLSTATE is no SQLite
    /// result code.
    #[must_use]
    pub fn is_busy(&self) -> bool {
        let Self::Database(sqlx::Error::Database(database)) = self else {
            return false;
        };
        database
            .try_downcast_ref::<sqlx::sqlite::SqliteError>()
            .and_then(sqlx::error::DatabaseError::code)
            .and_then(|code| code.parse::<i64>().ok())
            .is_some_and(|code| code & 0xff == 5)
    }
}

/// Database connection and management.
pub use connection::{
    DaemonDatabaseKeying, Database, DatabaseBackend, HealthCheckResult, MigrationLockWait,
    PoolConfig, PoolStats, PostgresConfig, ReadConsistency, RoutedReads, SingleOwnerTenantContext,
    SslMode, TenantTransactionContext, is_lock_timeout_message, migrate_postgres_to_current,
    sqlite_file_is_plaintext, sqlite_file_of_url,
};

/// Re-export of the sqlx connection-pool type the [`LeaseStore`] (and
/// other stores) operate over, so downstream crates can name the pool
/// type the lease write-through threads through without depending on
/// `sqlx` directly.
pub use sqlx::AnyPool;

/// Delegated Agent persistence (Phase F.1 + F.4 + F.12).
pub use delegated_agents::{
    AUDIT_LOG_DEFAULT_LIMIT, AUDIT_LOG_MAX_LIMIT, AuditLogFilter, AuditLogPage,
    DELEGATED_AGENT_SPEND_ROLE, DelegatedAgentPatch, DelegatedAgentTurn, DelegatedAgentsStore,
    ListAgentsFilter, NewAuditLogEntry, NewDelegatedAgent, NewDelegatedAgentSession,
    NewWorkspaceTemplate, WorkspaceTemplatePatch, delegated_agent_spend_campaign,
};

/// Cloud-VM enrollment persistence (M13): bootstrap-token jti store
/// and second-stage pickup staging. M14 adds [`IssuedSvidStore`] for the
/// rotation eligibility / revocation table.
pub use enrollment::{
    BootstrapPickupRow, BootstrapPickupStore, ConsumeJtiOutcome, EXECUTOR_CLASS_MANAGED,
    EXECUTOR_CLASS_STANDARD, EnrollmentJtiStore, IssuedSvidRow, IssuedSvidStore,
    ManagedExecutorClass, ManagedHostOs, PickupRedeemOutcome, SVID_SCOPE_EXECUTOR,
    SVID_SCOPE_SESSION, SvidSessionScope, session_is_live_on,
};

/// Replay / retry state of the provider-neutral inbound message API.
pub use inbound_email_nonces::{InboundEmailNonceStore, NonceClaim, NonceState};

/// WebUI sessions that outlive a restart (WebUI-PRD WSIGN-AREQ3).
pub use webui_sessions::{WebuiSessionRow, WebuiSessionStore};

/// The owners of the login mailboxes (the production login-mailbox entry
/// point, Inbound Email M3B): the tenant-scoped owner rows whose mailbox ids
/// key the tenant-less login tables.
pub use inbound_login_mailbox_owners::{
    CHANNEL_STATE_ACTIVE, CHANNEL_STATE_PENDING_VERIFICATION, ClosePendingOutcome,
    InboundLoginMailboxOwners, LOGIN_MAILBOX_OWNERS_TABLE, LoginArrivalRow, LoginMailboxChange,
    LoginMailboxCreateOutcome, LoginMailboxOwnerRow, NewLoginMailbox, NewPendingLogin,
    RotatedAddress,
};
/// Shared login-mailbox state of the inbound email bridge: the login address
/// registry, pending logins and the sealed login mail held for them.
pub use inbound_login_mailboxes::{
    HoldOutcome, INBOUND_LOGIN_MAIL_KEY_ENV, InboundLoginMailboxStore, LOGIN_ARRIVAL_RETENTION_MS,
    LoginAddressRow, LoginMailKey, LoginRequestRow, NewLoginRequest, TakeOutcome,
    login_token_sha256,
};

/// Change notification for the account limits tables (in-process broadcast plus
/// a watcher for other processes' writes), for the dashboard's SSE stream.
pub use account_limit_changes::{AccountLimitChange, AccountLimitChanges, ChangeOrigin};
/// The account limits dashboard store: usage-limit windows, their history,
/// credential facts and collector bookkeeping
/// (specs/Account-Limits-Dashboard.md).
pub use account_limits::{
    AccountLimitStore, BatchMembers, CollectorExerciseState, CollectorStateRow,
    DeviceClientBinding, DeviceIngestProgress, DeviceRosterAccount, DeviceStatusRow,
    HISTORY_DAILY_RETENTION_MS, HISTORY_FULL_RETENTION_MS, HISTORY_HOURLY_RETENTION_MS,
    HISTORY_READ_LIMIT, HistoryPage, HistoryUntil, ImportReport, LATEST_BINDING_REASON_MAX_LEN,
    LatestBindingRow, LatestChange, LatestWindowRow, LimitObservationRow, PruneReport,
    PulledWindowRow, REFRESHING_RESTATE_MS, REMERGE_CANDIDATES, RecordOutcome, SyncCursorRow,
    UnsyncedHold, WindowKey,
};
/// The hub's copy of each account's standing record
/// (specs/Account-Onboarding.md § The standing record, MAS-AREQ8).
pub use account_standings::AccountStandingStore;
/// Learned prompt-cache lifetime samples: the idle gap before a session-tied
/// request on a `learned` cache surface and whether it read the cache, from
/// which the cache-warmth estimate fits a surface's lifetime
/// (specs/Inbox-Prioritization.md).
pub use cache_gap_samples::{CacheGapSampleRow, CacheGapSampleStore};
/// The captcha spend ledger on the server (AQ12).
pub use captcha_ledger::{
    CaptchaCapKind, CaptchaLedgerStore, CaptchaReservationRequest, CaptchaReserveOutcome,
    CaptchaSettleOutcome, CaptchaSpend, CaptchaSuspension,
};
/// The claim log of Claude's banked resets (CLD-AREQ17, CLD-M11).
pub use claude_reset_claims::{
    NewResetClaim, ResetClaimAnswer, ResetClaimRow, ResetClaimState, ResetClaimStore,
    ResetClaimTrigger, ResetReserveOutcome,
};
/// The cloud-session launcher's account records and launch log
/// (Claude-Code-Web.md § Design: preflight, launcher and depletion policy, CLD-M3).
pub use cloud_launcher::{
    CloudAccountRecordStore, CloudLaunchEnd, CloudLaunchOutcome, CloudLaunchRow, CloudLaunchStore,
    NewCloudLaunch,
};
/// The cloud-session watcher's rows, event log and sink checkpoints
/// (Claude-Code-Web.md § Design: events and waiting states, CLD-M4).
pub use cloud_session_watch::{CloudWatchRow, CloudWatchStore, NewCloudEvent, StoredCloudEvent};
/// The cloud-session registry (Claude-Code-Web.md § Registry, CLD-AREQ1).
pub use cloud_sessions::{CloudSessionStore, StoredCloudSession};
pub use credential_pool_claims::{
    CredentialPoolClaimStore, NewPoolClaim, PoolClaim, PoolClaimRelease, PoolClaimState,
    ReserveOutcome,
};
/// The remote proxy's stored usage bindings (LRC-AREQ1, "A binding outlasts a
/// hub restart").
pub use llm_proxy_usage_bindings::{ProxyUsageBinding, ProxyUsageBindingStore};
pub use llm_proxy_usage_records::{ProxyUsageRecordStore, StoredUsageRecord};
/// The database's spend-admission locks: a transaction-scoped advisory lock
/// per task and per organization on PostgreSQL (specs/Task-Orchestration-SDK.md
/// "Spend budget").
pub use spend_admission_lock::SpendAdmissionLock;
/// The spend ledger: per-turn spend entries and the window rollups of every
/// scope a turn falls under, written in one transaction
/// (specs/Spend-Circuit-Breakers.md).
pub use spend_ledger::{
    AbsoluteTopUpFault, BudgetAncestorCeiling, BudgetAncestorGap, BudgetAncestorTopUp,
    BudgetApproval, BudgetApprovalOutcome, BudgetCeilingBase, BudgetCeilingGap,
    BudgetRaisedCeiling, BudgetTopUpAmount, SpendApprovalUnit, SpendLedgerEntry, SpendLedgerStore,
    SpendRecordOutcome, SpendRollupKey, SpendTurn, SpendTurnScopes, SpendWindowRollup,
    SpendWindowShare, below_hard_threshold, minimum_top_up,
};
/// The recorded state of each workspace's spend circuit breaker, one row per
/// window epoch, written on a transition (specs/Spend-Circuit-Breakers.md
/// "Workspace-Template Circuit Breaker").
pub use workspace_breakers::{
    WorkspaceBreakerReading, WorkspaceBreakerRecord, WorkspaceBreakerState, WorkspaceBreakerStore,
};

/// Per-session prompt snapshots (specs/Enabled-Practices.md "Prompt assembly").
pub use prompt_snapshots::{PromptSnapshotStore, StoredPromptSnapshot};

/// The installer of each Manager session (specs/Manager-Agent.md FM-REQ52,
/// FM23 step 5).
pub use manager_session_installers::ManagerSessionInstallers;

/// The remote LLM proxy's tokens, device revocations and fingerprint report
/// (specs/Remote-LLM-Proxy.md).
pub use llm_proxy::{
    ACCOUNT_LIMITS_READ_SCOPE, ACCOUNT_LIMITS_WRITE_SCOPE, DeviceTokenRefusal,
    LLM_USAGE_WRITE_SCOPE, LlmProxyStore, NewProxyToken, ProxyRegistrationRow, ProxyTokenFilter,
    ProxyTokenKind, ProxyTokenRow, RevokedDeviceRow, SERVICE_TOKEN_SCOPES, SESSION_LAUNCHERS_CHUNK,
    session_launchers_on, session_launchers_sql,
};

/// Delegated Agent audit-log row (re-exported from the domain-types
/// crate where the canonical definition lives; surfaced here so
/// downstream crates can name it without depending on
/// `ah-domain-types::delegated_agent::AuditLogEntry` directly).
pub use ah_domain_types::delegated_agent::AuditLogEntry;

/// Delegated Agent pending-draft persistence (Phase F.9).
pub use pending_drafts::{
    DRAFTS_DEFAULT_LIMIT, DRAFTS_MAX_LIMIT, DraftAttachment, DraftDecision, DraftStatus,
    ListDraftsFilter, NewPendingDraft, PendingDraft,
};

pub use approval_front_ends::{
    ApprovalFrontEnd, ApprovalFrontEnds, Enrolled as FrontEndEnrolled, MAX_FRONT_END_NAME_LEN,
};
/// The fleet balance history: samples and waste events (FBAL-M4).
pub use fleet_balance_history::{
    BalanceRollupRow, BalanceSampleRow, FleetBalanceHistory, WasteRow,
};
/// The Fleet Balance remedies, their snoozes and standing rules (FBAL-M4).
pub use fleet_remedies::{
    FleetRemedies, RemedyInserted, RemedyListFilter, RemedyModified, RemedyReplaced, RemedyRow,
    RemedyRule, RemedySnooze,
};
/// The passkeys people register to confirm themselves on a hosted deployment
/// (APR-AREQ6).
pub use person_passkeys::{MAX_CREDENTIAL_ID_LEN, PersonPasskey, PersonPasskeys, Registered};
pub use voice_call_records::{CallRecordStore, MAX_CALL_RECORDS_PER_READ, StoredCallRecord};

/// Scheduled Tasks persistence (Phase S.1).
pub use scheduled_tasks::{
    DbError as ScheduledTasksDbError, ScheduledTasksStore, WakeupKind, WakeupSignal,
};

/// Executor capability advertisement persistence (M8.d).
pub use executor_features::{
    ExecutorFeaturesStore, HOSTED_EXECUTOR_FEATURES_GATEWAY_POLICY,
    HOSTED_EXECUTOR_FEATURES_GATEWAY_UPDATE_COLUMNS,
};

/// Durable instance-lease store (Durable-Execution-State-and-HA M1): the
/// write-ahead lease layer (I1/I2/I3) plus the shared `lease_id` +
/// `ah-owner=<deployment-id>` tag-stamping helpers.
pub use instance_leases::{
    AH_LEASE_TAG, AH_OWNER_TAG, DEFAULT_MAX_SESSION_LIFETIME_SECS, DesiredState, InstanceLease,
    IntendParams, LeaseError, LeaseKind, LeaseResult, LeaseState, LeaseStore,
    MAX_SESSION_LIFETIME_CEILING_SECS, lease_tags, owner_tags, session_instance_deadline,
    unix_to_lease_timestamp,
};

pub use quarantine::{ObservedUnknown, QuarantineRecord, QuarantineStore};

/// Local resource-intent ledger (Task-Resource-Management M1): the durable
/// R1/R2 write-ahead record — an owning-branch ownership root plus per-resource
/// intents committed with `state=creating` BEFORE any provider create side
/// effect (R1), identity written back idempotently keyed by the intent token
/// (R2), and a confirm-before-terminal transition to `terminated`.
/// [`TenantResourceIntentStore`] is one organization's signed, owner-stamped
/// view of the same ledger for hosted request paths.
pub use resource_intents::{
    BranchRecord, HOSTED_ORG_RESOURCE_LEDGER_CLEAR_ARGUMENT_TYPES,
    HOSTED_ORG_RESOURCE_LEDGER_CLEAR_ARGUMENTS, HOSTED_ORG_RESOURCE_LEDGER_CLEAR_FUNCTION,
    HOSTED_ORG_RESOURCE_LEDGER_CLEAR_POLICY, HOSTED_ORG_RESOURCE_LEDGER_CLEAR_RESULT,
    HOSTED_ORG_RESOURCE_LEDGER_CLEAR_SEARCH_PATH, PERSISTENT_RESOURCE_KIND_PREFIX, ResourceIntent,
    ResourceIntentPlan, ResourceIntentState, ResourceIntentStore, ResourceProvider,
    TenantResourceIntentStore, hosted_org_resource_ledger_clear_body,
    hosted_org_resource_ledger_clear_policy_using,
};

pub use binding_budgets::{BUDGET_UNITS, BindingBudgets, StoredBindingBudget};
/// Where a persistent branch's working copy lives: the durable locator
/// `ah branch exec` / `ah branch enter` resolve a branch id or `--name`
/// against. It is a locator only — cleanup authority stays in
/// `resource_intents`.
pub use branch_workspaces::{BranchWorkspace, BranchWorkspaceStore, NewBranchWorkspace};
pub use chat_install_resolvers::{
    HOSTED_CHAT_INSTALL_RESOLVER_POLICY, HOSTED_CHAT_INSTALL_RESOLVER_RESULT,
    HOSTED_CHAT_INSTALL_RESOLVER_SEARCH_PATH, HOSTED_GITHUB_INSTALL_RESOLVER_ARGUMENT_TYPES,
    HOSTED_GITHUB_INSTALL_RESOLVER_ARGUMENTS, HOSTED_GITHUB_INSTALL_RESOLVER_BODY,
    HOSTED_GITHUB_INSTALL_RESOLVER_FUNCTION, HOSTED_GITLAB_INSTALL_RESOLVER_ARGUMENT_TYPES,
    HOSTED_GITLAB_INSTALL_RESOLVER_ARGUMENTS, HOSTED_GITLAB_INSTALL_RESOLVER_BODY,
    HOSTED_GITLAB_INSTALL_RESOLVER_FUNCTION,
};
/// CFG7 database virtual-files source: named-file store keyed by
/// `(org_id, scope, scope_key, name)` that holds the content an `ah-db://`
/// file-reference points at (a reviewer prompt, an org constraints spec, a
/// person's profile prose). Credentials/secrets are deliberately NOT stored
/// here — they stay on the encrypted vault credential-sync path.
pub use config_files::{ConfigFile, ConfigFilesStore, FileScope, NewConfigFile};
/// CFG3 database configuration source: named-fragment store keyed by
/// `(org_id, scope, scope_key, fragment_name)` that assembles a database
/// configuration layer's effective document (the disjoint union of its
/// fragments plus their pins) for injection into `config_core`.
pub use config_fragments::{
    ConfigFragment, ConfigFragmentsStore, FragmentScope, NewConfigFragment, assemble_documents,
};
pub use connector_proposals::{
    ConnectorProposalEffect, ConnectorProposalFilter, ConnectorProposalRow, ConnectorProposalStore,
    EffectOutcome, NewEffectClaim, ProposalOutcomeWrite,
};
pub use conversation_dispatches::{
    APPROVALS as DISPATCH_APPROVALS, ConversationDispatches, NewDispatch, StoredDispatch,
};
pub use direct_sessions::{DirectSessionDeletions, DirectSessionRecord, DirectSessions};
pub use email_agent_messages::{
    EmailAgentMessages, EmailThreadOwner, EmailThreadOwnerKind, NewAgentMessage,
    StoredAgentMessage, normalize_message_id,
};
pub use email_outbound::{EmailOutbound, NewOutbound, OutboundState, ReplyTarget, StoredOutbound};
pub use email_suppressions::{
    EmailSuppressions, MAX_ADDRESS_LEN, Suppression, SuppressionReason, normalize_address,
};
pub use email_threads::{
    EmailThreads, MAX_REPLIES_PER_THREAD, NewReply, ReplyReceipt, ReplyRecordOutcome, ReplyState,
    SentOnThread, StoredReply, StoredThread, ThreadOutcome, ThreadTurn,
};
pub use execution_contracts::{
    CALLER_KINDS, ContractInsertOutcome, ExecutionContracts, FirstTaskSession, NewContract,
    StoredContract,
};
pub use execution_profiles::{
    ActivationConflict, BindingRevision, ExecutionProfileRevisions, NewBinding, NewRevision,
    ORG_LEVEL_TEAM_KEY, ProfileBinding, PublishedRevision,
};
/// Each organization's owner grants record: its approvals of installed
/// Extensions' capabilities and their install records.
pub use extension_owner_grants::{ExtensionOwnerGrantsStore, OwnerGrantsRecord};
/// Persisted per-command consent records for untrusted `[branch]` lifecycle
/// hooks (M17): a repo/repo-user hook is consent-gated, the consent is durable
/// so it is not re-prompted, and a changed command text re-prompts.
pub use hook_consent::{HookConsentRecord, HookConsentStore, hash_command_text};
pub use imported_sessions::{
    IMPORT_PARENT_RELATIONS, ImportKey, ImportProvenanceFields, ImportedSessionRecord,
    ImportedSessions, NativeFileState, NewImportedSession,
};
pub use inbox_cursors::{InboxCursorKey, InboxCursorRecord, InboxCursorStore};
pub use manager_item_evaluations::{ManagerItemEvaluationRecord, ManagerItemEvaluations};
pub use recording_generations::RecordingGenerations;
pub use recording_summaries::{
    RecordingSummaries, RecordingSummaryPosition, RecordingSummaryRecord, RecordingUsageFold,
};
pub use repository_fetcher::{
    BackoffSettings, BranchMove, CheckoutActivity, CheckoutRemote, InterestRecord, KeepRecord,
    MirrorKind, RemoteRecord, RemoteRegistration, RemoteState, RemoteTier, RepositoryFetcherStore,
    RepositoryFetcherStoreError, RepositoryFetcherStoreResult, RoundOutcome, RoundRecorded,
    backoff_secs,
};
pub use session_delivery_operations::{
    DELIVERY_EVIDENCE_BOUNDARY, DELIVERY_EVIDENCE_BOUNDARY_UNCONFIRMED, DELIVERY_EVIDENCE_CHANNEL,
    DELIVERY_EVIDENCE_STRUCTURED, DELIVERY_EVIDENCE_TERMINAL_UNVERIFIED, NewSessionDelivery,
    PromptStatus, SessionDeliveryAuditEvent, SessionDeliveryClaim, SessionDeliveryCompletion,
    SessionDeliveryEvent, SessionDeliveryFinalization, SessionDeliveryOperation,
    SessionDeliveryProjectionEvent, SessionDeliveryState, SessionDeliveryStore,
    SessionDeliveryStoreError, SessionDeliveryStoreResult, hosted_session_delivery_worker_role,
    stable_session_delivery_operation_id,
};
pub use session_suggestions::{
    NewSessionSuggestion, SessionSuggestionRecord, SessionSuggestionStore,
};
pub use session_wait_state::{
    SessionCardRow, SessionPresence, SessionWaitStateRecord, SessionWaitStateStore, StatusDrift,
    WaitStateOrigin, WaitStateProgress,
};
pub use share_grants::{
    HOSTED_SHARE_GRANT_RESOLVER_ARGUMENTS, HOSTED_SHARE_GRANT_RESOLVER_BODY,
    HOSTED_SHARE_GRANT_RESOLVER_FUNCTION, HOSTED_SHARE_GRANT_RESOLVER_POLICY,
    HOSTED_SHARE_GRANT_RESOLVER_RESULT, HOSTED_SHARE_GRANT_RESOLVER_SEARCH_PATH, NewShareGrant,
    ResolvedShareGrant, ShareGrantRecord, ShareGrantStore,
};
/// Durable task operations (Graph-Workflows GW1): one row per (task, scope,
/// key), created by a uniqueness-enforced insert and changed only by
/// compare-and-swap on its revision, so every replica of a fleet agrees on
/// which one owns a dispatch.
pub use task_operations::{
    DispatchClaim, ExecutionLease, HOSTED_BACKGROUND_OPERATION_COLUMNS, HOSTED_PROGRESS_POLICY,
    HOSTED_PROGRESS_POLICY_PREDICATE, HOSTED_SWEEP_POLICY, HOSTED_SWEEP_POLICY_PREDICATE,
    InsertOutcome, LabelledSession, SweptOperation, TaskOperationFilter, TaskOperationRow,
    TaskOperationStore, TaskOperationSweepReader, UnsettledOperation, WaitRegistration,
};
/// Buffered wait events (Graph-Workflows GW2): delivered once per (task,
/// event id), consumed once per event and at most once per wait, by
/// conditional writes the database decides.
pub use task_wait_events::{
    DeliverOutcome, TaskWaitEventStore, WaitEventMatch, WaitEventRow, wait_event_timestamp,
};
pub use vcs_activity::{
    VcsActivityCommit, VcsActivityStore, VcsActivityStoreError, VcsActivityStoreResult,
    VcsAuthorFeatureRecord, VcsAuthorRecord, VcsAuthorStore, VcsForgeLookup,
};
/// Durable workflow-graph runs and their node instances (Graph-Workflows
/// GW4): one row per (task, key), controller steps committed by
/// compare-and-swap together with the instances they wrote.
pub use workflow_runs::{
    HOSTED_BACKGROUND_RUN_COLUMNS, HOSTED_RUN_PROGRESS_POLICY,
    HOSTED_RUN_PROGRESS_POLICY_PREDICATE, NodeInstanceRow, RunInsertOutcome, UnsettledRun,
    WorkflowRunRow, WorkflowRunStore, WorkflowRunSweepReader,
};
pub use workspace_catalog::{
    AcceptedSource, CatalogConflict, CatalogWorkspace, CreateOutcome, EnrollOutcome, Enrollment,
    EnrollmentRecord, EnrollmentState, HOSTED_WORKSPACE_FEED_SWEEP_POLICY,
    HOSTED_WORKSPACE_FEED_SWEEP_POLICY_USING, SourceKind, UnenrollOutcome, WorkspaceCatalog,
};
pub use workspace_feed::{
    FeedAppendOutcome, FeedArtifact, FeedClass, FeedEvent, NewFeedEvent, RefMove, RefUpdateOutcome,
    SessionMirrorOutcome, SessionNotification, WorkspaceFeedError, WorkspaceFeedResult,
    WorkspaceFeedStore,
};
pub use workspace_references::{
    CatalogEntryRef, ConfigKeyReference, ReferenceFamily, ReferenceSite, SessionConfigScope,
    StoredReference, WorkspaceReferences,
};

/// Independent safety-action store (Durable-Execution-State-and-HA M8 §4):
/// the emergency ledger that keeps stop/terminate available during a Postgres
/// outage — a strongly-consistent conditional-create store INDEPENDENT of the
/// OLTP pool, with the shipped filesystem-atomic backend.
pub use safety_action_store::{
    ActionId, CreateResult, FsSafetyActionStore, Page, SafetyActionKind, SafetyActionRecord,
    SafetyActionRequest, SafetyActionResult, SafetyActionStore, SafetyStoreError,
    SafetyStoreResult,
};

/// Database-time helpers (Durable-Execution-State-and-HA M4 §4): lease
/// deadlines + expiry are computed/compared in DB time, never host clocks.
pub use db_time::{db_now, db_now_conn, db_now_plus, db_now_plus_conn};

pub use extension_setup::{ExtensionSetupStore, SetupPlanRow, SetupPlanState, SetupRecordRow};
pub use session_connector_records::{
    RecordInsert, SessionConnectorRecordContent, SessionConnectorRecordRow,
    SessionConnectorRecordStore, SessionRegistrationTokenStore, TokenRegistration,
};
/// Agent Session Supervision M1 durable obligation, launch, claim, recovery,
/// continuation, and executor-assignment persistence.
pub use session_obligations::{
    ActivationPayloadIdentity, ActivationPayloadSource, AllocatedStart, AllocationFence,
    AllocationFenceAbsenceProof, COMMIT_TERMINAL_EVIDENCE_SOURCE, ContinuationAdmission,
    ContinuationAdmissionResult, ContinuationApproval, ContinuationEffectIds, ExecutionAdoption,
    ExecutionIdentity, ForkAdmission, HOSTED_SESSION_SUPERVISION_LEDGER_TABLES,
    InstructionConsumption, LaunchCapsuleKey, LaunchCapsuleRecord, LaunchFence,
    LaunchFenceAbsenceProof, LaunchModelSelection, MAX_RECOVERY_LEASE_SECONDS,
    NativeSessionIdRecording, NativeSessionIdentities, NewRecoveryEvidence, NewSessionObligation,
    ObligationManagementMode, PayloadPinState, PrerequisiteReadyProof, RecoveryAttempt,
    RecoveryClaim, RecoveryClaimAuthority, RecoveryLaunch, RecoveryStatusUpdate,
    RedactedLaunchCapsule, ReplacementAbsenceBoundary, ReplacementExecutionAbsence,
    ReplacementRunnerRetirement, ReplacementStopConfirmation, RunnerReportRecording,
    RuntimePayloadClassification, SessionObligation, SessionObligationLifecycleOperation,
    SessionObligationLifecycleProbe, SessionObligationStore, StartEffects, StartPhase,
    StoredContinuationOperation, StoredRecoveryEvidence, TerminalCommit,
    WORKSPACE_RESERVATION_LEDGER_ENV, ambiguous_instruction_generation, redact_launch_arguments,
};
/// Who spawned a session, in the one encoding the ledger stores it in — shared
/// by `ah review`'s registrar and the REST server's durable session store so
/// their rows cannot drift apart.
pub use session_parentage::SpawnParentage;
/// The local task manager's write-ahead record of the workspaces it must
/// remove when their sessions end (Git-Based-Snapshots.md § Cleanup, "Task
/// session worktrees").
pub use session_workspace_cleanups::{
    NewSessionWorkspaceCleanup, SessionWorkspaceCleanup, SessionWorkspaceCleanupStore,
};
/// Public telemetry badges (Public-Telemetry-Badges.md): a user's badge
/// settings, the per-user deduplicated commit / request ledger, and the
/// materialized per-user rollup.
pub use telemetry_badges::{
    BADGE_REQUEST_EVENT_KINDS, BadgeLedgerStore, BadgeObserver, BadgeOrgSettingsStore,
    BadgeOwnedSession, BadgeOwnedSessionRow, BadgeOwnerOrgStore, BadgeRequestEventPayload,
    BadgeSessionOwnership, BadgeUserRollupStore, CommitLedgerOutcome, HOSTED_BADGE_RELATIONS,
    HOSTED_BADGE_SERVICE_POLICY, HostedBadgeRelation, HostedBadgeScope, MaterializedBadgeRollup,
    PullRequestLedgerOutcome, StoredTelemetryBadgeConfig, TelemetryBadgeConfigStore,
    badge_owned_request_events_sql, connect_badge_service_pool, hosted_badge_service_role,
};
pub use voice_endpoints::{PinOutcome, VoiceEndpointRow, VoiceEndpointStore};

/// Admission control + per-workload connection budgets (Durable-Execution-
/// State-and-HA M8 §4): the connection-budget partition that keeps one queue
/// worker from starving the request path, and the saturation-keyed admission
/// gate that sheds NEW launches before the primary is exhausted while reserving
/// capacity for safety/control ops.
pub use admission::{
    AdmissionController, AdmissionDecision, AdmissionError, BudgetPermit, ConnectionBudget,
    DEFAULT_EXHAUSTION_THRESHOLD, DEFAULT_SHED_THRESHOLD, EmergencyPermit, OperationClass,
    SaturationSignal, Workload,
};

/// Operations outbox (Durable-Execution-State-and-HA M4 §4/§5): the durable
/// at-least-once / effectively-once substrate-mutation ledger, the canonical
/// identity tuple, and the provider-idempotency-token seed.
pub use operations::{
    ClaimedOp, DEFAULT_ANTISTARVE_SECS, EnqueueOp, IdentityTuple, OpError, OpResult, OpState,
    OperationsStore, antistarve_secs, provider_idempotency_key,
};

/// Org→cell directory + routing-generation fencing (Durable-Execution-State-and-
/// HA M9): the cell-based-topology routing layer. The directory maps org → home
/// cell with heavily-cached, safe-when-unavailable reads and versioned org-move
/// records; [`OrgCellDirectory::admit_write`] is the cell-level analogue of the
/// §4 shard-epoch fence (a monotonic routing generation per org, checked on every
/// write, with no dual-write interval); [`OrgMove`] re-homes an org cell→cell via
/// the durable migration machinery; [`CrossCellAggregator`] is the async read-side
/// cross-cell roll-up; [`CellBoundarySignal`] is the explicit operational trigger.
pub use org_cell_directory::{
    CellAggregate, CellBoundarySignal, CellOrgState, CrossCellAggregator, DirectoryError,
    DirectoryResult, FenceReason, OrgCellDirectory, OrgCellRoute, OrgMove, OrgRoute,
    OrgRouteHistory, RouteState, WriteAdmission,
};

/// Shard ownership coordinator (Durable-Execution-State-and-HA M4 §4):
/// leaderless claim + DB-time lease renewal + the shard-split state machine
/// over the `shards`/`server_nodes` tables, plus the canonical `shard_id`
/// constructor.
pub use shards::{
    BusyBackoff, ClaimOutcome, DEFAULT_CELL_ID, DEFAULT_PARTITION_ID, DEFAULT_SHARD_KIND,
    SalvageWindowStore, ServerNodeStore, Shard, ShardError, ShardResult, ShardStore, SplitState,
    shard_id_for,
};

/// The explicit write-coordination mode of a deployment and one replica's
/// identity in it (Durable-HA M14's selector, pulled forward by FHA-M8).
pub use coordination_mode::{CoordinationMode, ReplicaIdentity, ReplicaIdentityError};
pub use daemon_channels::{
    DaemonChannelOwner, DaemonChannelStore, HOSTED_NO_REQUEST_ACCESS_HUB_HA_TABLES,
};
pub use executor_session_routes::{ExecutorSessionRoute, ExecutorSessionRouteStore};
pub use restore_barriers::RestoreBarrierStore;

/// Database leases with fencing terms for the jobs one hub replica runs at a
/// time (FHA-M8 G5, FHA-AREQ8) and Durable-HA M17's single inventory worker
/// per cloud account.
pub use singleton_leases::{
    EffectClaimStore, FencedClaim, FencingToken, InventoryLeaseStore, InventoryScope, LeaseTerm,
    PrewarmClaimStore, SingletonLeaseStore,
};

/// Which hub replica owns each session (Durable-Execution-State-and-HA § 10,
/// FHA-M8 G1): the `session_owners` rows a replica's startup reconciliation
/// is scoped by, and the adoption of sessions whose owner's node lease expired.
pub use session_owners::{AdoptedSession, SessionOwnerStore};

/// Team-actor shard ownership (Durable-Execution-State-and-HA M11 §4, axis 1):
/// the *optional, off-by-default* long-lived in-memory single-writer added only
/// for a demonstrably hot shard. [`PostgresShardCoordinator`] claims shard
/// leases over the M4 [`ShardStore`], runs the per-shard [`ShardActor`], and
/// fails a dead owner's shards over to a peer at `epoch + 1`; [`ShardSessionApi`]
/// is the unchanged write API served either by the DB-claimed executor (default)
/// or the actor (enabled); [`ActorLocalitySignal`] is the typed load signal.
pub use shard_coordinator::{
    ActorLocalitySignal, CoordinatorConfig, CoordinatorError, CoordinatorResult,
    DbClaimedShardExecutor, PostgresShardCoordinator, SessionWrite, ShardActor, ShardActorHandle,
    ShardSessionApi,
};

/// Executor-side accepted-epoch store (Durable-Execution-State-and-HA M4 §4):
/// the executor's durable, per-`(cell_id, shard_id)` highest-accepted epoch
/// used to reject stale-owner RPCs across process restarts.
pub use executor_epoch::{EpochCheck, ExecutorEpochError, ExecutorEpochResult, ExecutorEpochStore};

/// Agent liveness + session execution-epoch fencing + split-brain-safe restart
/// (Task-Resource-Management M8 §8): the agent-level twin of the shard-epoch
/// machinery. [`SessionEpochFence`] is the in-memory authoritative-sink fence
/// (reject any effect below the highest granted epoch), [`SessionEpochStore`] its
/// durable per-`session_id` high-water store, [`classify_liveness`] the §8.1
/// unreachable-≠-dead policy, and [`RestartCoordinator`] the §8.3/§8.4/§8.6
/// `bump → STONITH → confirm-gone → launch` state machine over an injectable
/// [`SubstrateController`].
pub use session_fence::{
    EffectKind, FenceDecision, HealthSignal, LivenessVerdict, RestartCoordinator, RestartError,
    RestartPhase, ResumePlan, ResumeSource, SessionEpoch, SessionEpochFence, SessionEpochStore,
    SessionEpochStoreError, SessionEpochStoreResult, SubstrateController, classify_liveness,
};

/// Rate-limit wait-out parking and its scheduled wake-up (RAR5): a parked
/// session is `Dormant` with an active park-mode wait in its durable log.
pub use rate_limit_parking::{
    PARKABLE_SESSION_STATUSES, ParkedRateLimitWait, RATE_LIMIT_PARKED_STATUS,
    RATE_LIMIT_WAIT_WATCHDOG_GRACE_MS, RateLimitParkError, active_rate_limit_wait,
    active_rate_limit_wait_in_tree, complete_rate_limit_wait, due_rate_limit_wakeups,
    park_session_for_rate_limit, parked_candidates_sql, parked_rate_limit_waits,
};

/// Non-cooperative server-crash recovery (Task-Resource-Management M9 §9): the
/// uncooperative counterpart of the cooperative hot-upgrade handoff.
/// [`take_over_crashed_shard`] composes the REAL [`ShardStore`] leaderless
/// claim + epoch bump on lease expiry; [`classify_handoff`] decides
/// cooperative-vs-crash (and the effective salvage window) from the durable
/// [`SalvageWindowStore`]; [`classify_salvage`] decides, per agent, salvage
/// (re-adopt within the window) vs recover (the §8 fence → STONITH → resume
/// path); [`shard_owner_lease_expired`] is the DB-time expiry check.
pub use crash_recovery::{
    DORMANT_SESSION_STATUSES, DynamicCredentialSeed, HandoffKind, ResumeAccountCandidate,
    ResumeAccountError, ResumedAccountBinding, SalvageDisposition, TakeoverOutcome,
    classify_handoff, classify_salvage, mark_resumed_session_live, resume_session_account_affinity,
    shard_owner_lease_expired, take_over_crashed_shard,
};

/// Executor-gateway ownership coordinator (Durable-Execution-State-and-HA M5
/// §4, axis 2): leaderless claim + DB-time lease over the `executor_gateways`
/// table — a gateway owns the QUIC connection for each executor, one lease per
/// `(cell_id, executor_id, org_id)` and independent of the teams it serves.
pub use executor_gateways::{
    ExecutorGateway, ExecutorGatewayStore, GatewayClaim, GatewayError, GatewayResult,
    HOSTED_COMMANDS_GATEWAY_POLICY, HOSTED_COMMANDS_GATEWAY_UPDATE_COLUMNS,
    HOSTED_COMPUTE_ORDER_DEFINER_SEARCH_PATH, HOSTED_COMPUTE_ORDER_OWNER_READ_POLICY,
    HOSTED_COMPUTE_ORDER_OWNER_UPDATE_POLICY,
    HOSTED_COMPUTE_ORDER_RECORD_ENROLLMENT_ARGUMENT_TYPES,
    HOSTED_COMPUTE_ORDER_RECORD_ENROLLMENT_ARGUMENTS, HOSTED_COMPUTE_ORDER_RECORD_ENROLLMENT_BODY,
    HOSTED_COMPUTE_ORDER_RECORD_ENROLLMENT_FUNCTION, HOSTED_COMPUTE_ORDER_RECORD_ENROLLMENT_RESULT,
    HOSTED_COMPUTE_ORDERS_FOR_ENROLLMENT_ARGUMENT_TYPES,
    HOSTED_COMPUTE_ORDERS_FOR_ENROLLMENT_ARGUMENTS, HOSTED_COMPUTE_ORDERS_FOR_ENROLLMENT_BODY,
    HOSTED_COMPUTE_ORDERS_FOR_ENROLLMENT_FUNCTION, HOSTED_COMPUTE_ORDERS_FOR_ENROLLMENT_RESULT,
    HOSTED_EXECUTOR_GATEWAY_POLICY, HOSTED_EXECUTOR_GATEWAY_PRESENCE_FUNCTION,
    HOSTED_EXECUTOR_GATEWAY_PRESENCE_POLICY, HOSTED_EXECUTOR_GATEWAY_PRESENCE_RESULT,
    HOSTED_EXECUTOR_GATEWAY_PRESENCE_SEARCH_PATH, HOSTED_GATEWAY_SESSION_PLACEMENT_ARGUMENT_TYPES,
    HOSTED_GATEWAY_SESSION_PLACEMENT_ARGUMENTS, HOSTED_GATEWAY_SESSION_PLACEMENT_BODY,
    HOSTED_GATEWAY_SESSION_PLACEMENT_FUNCTION, HOSTED_GATEWAY_SESSION_PLACEMENT_POLICY,
    HOSTED_GATEWAY_SESSION_PLACEMENT_RESULT, HOSTED_GATEWAY_SESSION_PLACEMENT_SEARCH_PATH,
    HOSTED_ISSUED_SVIDS_GATEWAY_POLICY, HostedComputeOrder, hosted_compute_orders_for_enrollment,
    hosted_executor_gateway_presence_body, hosted_executor_gateway_role,
    hosted_gateway_session_placement_is_live, hosted_record_compute_order_enrollment,
    verify_executor_gateway_database,
};
pub use executor_team_authorizations::{ExecutorTeamAuthorization, ExecutorTeamAuthorizationStore};

/// Executor credential grants (Durable-Execution-State-and-HA §4, "No
/// long-lived secrets in durable payloads"): the sealed, single-use grant a
/// durable `ExecuteAgent` command references instead of carrying credential
/// values, redeemed by the executor over its SVID-authenticated connection.
pub use executor_credential_grants::{
    CREDENTIAL_REFERENCE_PREFIX, CredentialGrantInstall, CredentialRedemptionError,
    CredentialSealError, EXECUTOR_CREDENTIAL_KEY_ENV, ExecutorCredentialGrantStore,
    ExecutorCredentialKey, GrantBinding, HOSTED_CREDENTIAL_GRANTS_DELIVERY_POLICY,
    HOSTED_CREDENTIAL_GRANTS_GATEWAY_POLICY, HOSTED_CREDENTIAL_GRANTS_GATEWAY_UPDATE_COLUMNS,
    NewCredentialGrant, SealedCredentialGrant, reference_sha256, seal_credential_grant,
};
pub use hosted_executor_assignments::{
    END_SESSION_COMMAND_TTL_SECS, HostedExecutorAssignment, HostedExecutorAssignmentStore,
    NewHostedExecutorAssignment, end_session_command_id, hosted_session_deadline,
};

/// Durable startup image-GC reconciliation status, and the daemon's durable
/// cloud image intents.
pub use image_gc_reconciliation::{
    CloudImageIntentRecordStore, CloudImageIntentStatusStore, ImageGcReconciliationCounters,
    ImageGcReconciliationRun, ImageGcReconciliationSource, ImageGcReconciliationStatus,
    ImageGcReconciliationStore,
};

/// Durable command queue (Durable-Execution-State-and-HA M5 §4): the work queue
/// between session workflows and executor gateways, with the full delivery
/// contract (claim/ordering/cancel/dead-letter/backpressure/retention).
pub use commands::{
    ClaimedCommand, CommandError, CommandResult, CommandState, CommandStore, DEFAULT_MAX_ATTEMPTS,
    DEFAULT_RETENTION_SECS, EnqueueCommand, ErrorClass, OwnedExecutor,
};

/// Executor-local non-idempotent command journal (Durable-Execution-State-and-HA
/// M5 §4): `received → started → succeeded | failed | outcome_unknown`, durable
/// across executor restarts; a crash in `started` → `outcome_unknown`, never
/// auto-re-executed.
pub use command_journal::{
    CommandJournalStore, DeliveryDecision, JournalEntry, JournalError, JournalResult, JournalState,
};

/// Durable session-event cursor (Durable-Execution-State-and-HA M5 §4): the
/// shared-DB event log + per-consumer cursor an SSE/WebSocket consumer resumes
/// from on reconnect to ANY replica.
pub use session_events::{
    ACCOUNT_EVENT_KINDS, AppendedSessionEvent, SessionEvent, SessionEventError, SessionEventHook,
    SessionEventResult, SessionEventStore, SharedSessionEventHook, account_event_kinds_sql,
    account_events_sql,
};

/// Executor event-spool + append-ack contract + data-class drop policy
/// (Durable-Execution-State-and-HA M8 §4, chunk M8c): the frame-identity tuple,
/// the durable deduped append store the gateway acks against only after a
/// durable append, the executor-local authoritative spool (envelope-encrypted +
/// checksummed segments) that resumes from the last cumulative ack on reconnect,
/// the per-session/per-tenant bounds + high/critical/hard marks, the data-class
/// drop policy (audit/lifecycle/command-outcome never dropped; required
/// recording pauses the session; best-effort/UI dropped with counters), and the
/// gateway→executor backpressure signal.
pub use event_spool::{
    AdmitOutcome, AppendOutcome, Backpressure, DataClass, EventAppendStore, EventFrame,
    ExecutorSpool, FrameId, KEY_LEN as SPOOL_KEY_LEN, SpoolCounters, SpoolError, SpoolMarks,
    SpoolResult, SymmetricKey,
};

/// Crypto-vault team-membership authority (Durable-Execution-State-and-HA M5 §4):
/// the live DB membership read internal owner routing re-checks for destructive
/// actions, over the `vault_team_members` KEY DIRECTORY (free-form `team_id`).
/// This is NOT the real team-ownership membership — see [`team_members`].
pub use team_membership::{MembershipError, MembershipResult, TeamMembershipStore};

/// Hosted posture of the vault-sync relations, split by owner kind into the
/// personal `user_vault_*` and the organization `vault_*` relations
/// (Platform-Login-and-Credential-Sync "Hosted vault storage"): shared by the
/// `ah-migrate` convergence and the real-hosted `ah-rest-server` boot check.
pub use vault_storage::{
    HOSTED_VAULT_RELATIONS, HOSTED_VAULT_USER_POLICY, HostedVaultOwnerCommand, HostedVaultRelation,
    HostedVaultScope, hosted_vault_owner_predicate,
};

/// First-class TEAM membership store + team roles (Org-Team OT3): the real
/// team-ownership relation over `team_members`, distinct from the crypto
/// `vault_team_members` directory above. Team roles (`team_admin | member |
/// viewer`) are resolved INDEPENDENTLY of org roles via [`team_members::team_role_grants`].
pub use team_members::{
    TeamMemberError, TeamMemberRow, TeamMemberStore, TeamPermission, TeamRole, team_role_grants,
};

/// Capability-aware placement matcher (M8.f) + Phase E.2 wiring.
pub use placement::{
    ExecutorPlacementMatcher, ExecutorUnmetReport, ExplainUnmetReport, InFlightSessionCounts,
    PlacementCandidate, PlacementError, PlacementScope, SessionPlacementRequest, UnmetConstraint,
    UnmetConstraintKind, UnmetFeatureReason,
};

/// Fleet Connect M1: the per-org executor-plane policy that can withhold
/// `executor.self_enroll` org-wide, and the tenant's `access_epoch`.
pub use executor_policy::{
    DEFAULT_POLICY_VERSION, DEFAULT_SELF_ENROLL_POLICY_NAME, OrgExecutorPolicy,
    OrgExecutorPolicyStore,
};

/// Fleet Connect M1: the executor plane's writer side of the tamper-evident
/// `policy_decision_log` (Executor-Enrollment.md §3.4.1).
pub use policy_decision_log::{
    ChainBreak, PolicyDecision, PolicyDecisionLogStore, PolicyDecisionOutcome, PolicyDecisionRow,
    hash_actor, hash_unauthenticated_actor,
};

/// Database models and operations.
pub use models::{
    AgentRecord,
    AgentStore,
    // Audit event types (M10 Audit milestone)
    AuditEventFilter,
    AuditEventId,
    AuditEventRecord,
    AuditEventStats,
    AuditEventStore,
    AuditEventType,
    // Branch catalog types
    BranchCatalogRecord,
    BranchCatalogStore,
    BranchStateDb,
    // Channel message types (chat history for Telegram/Slack/email dispatch)
    ChannelMessageDirection,
    ChannelMessageFilter,
    ChannelMessageRecord,
    ChannelMessageStore,
    // Login request types (Interactive-Login-Requests M0, top-level durable resource)
    CreateApprovalRequestParams,
    CreateAuditEventParams,
    // Feedback types (task-centric)
    CreateFeedbackRequestParams,
    CreateLoginRequestParams,
    // Starting point types (M7 — Session Starting Points)
    CreateStartingPointArtifactParams,
    CreateStartingPointParams,
    // Task types (first-class user entity)
    CreateTaskParams,
    // Workspace types (team-aware store, Org-Team OT4)
    CreateWorkspaceParams,
    DeleteZfsStartingPointClosureClaim,
    // Draft types
    DraftRecord,
    DraftStore,
    FeedbackDeliveryBacklogItem,
    FeedbackDeliveryPrecondition,
    FeedbackRequestFilter,
    FeedbackRequestId,
    FeedbackRequestOrder,
    FeedbackRequestRecord,
    FeedbackRequestStore,
    FeedbackStatus,
    FeedbackTagsUpdate,
    FeedbackType,
    // Filesystem operation types
    FsOperation,
    // Other types
    FsSnapshotRecord,
    FsSnapshotStore,
    KvStore,
    LIVE_ACCOUNT_SESSION_STATUSES,
    LoginRequestFilter,
    LoginRequestId,
    LoginRequestRecord,
    LoginRequestStore,
    LoginStatus,
    MAX_PERSISTED_RECIPE_TOML_BYTES,
    PendingSessionInsert,
    PersistedStartingPointBacking,
    PublishZfsStartingPointClosure,
    RecordLayer3ProjectImageArtifactParams,
    RecordLayer4BranchStartingPointArtifactParams,
    // Recordings index (Dev-VM-Sessions M3 AHR streaming HWM + finalize state)
    RecordingsIndexRecord,
    RecordingsIndexStore,
    RepoRecord,
    RepoStore,
    // Repository catalog types (multi-repository support)
    RepositoryCatalogRecord,
    RepositoryCatalogStore,
    RepositoryMetadataRecord,
    RequestKind,
    RuntimeRecord,
    RuntimeStore,
    SessionHandleFilter,
    SessionListFilter,
    SessionListKey,
    SessionListPage,
    SessionRecord,
    SessionStore,
    StartingPointFilter,
    StartingPointRecord,
    StartingPointStore,
    TASK_LAUNCH_PARAMS_BY_SESSION_SQL,
    TaskFilter,
    TaskId,
    TaskLaunchParamsRecord,
    TaskLaunchParamsStore,
    TaskRecord,
    TaskStore,
    UpdateFeedbackRequestParams,
    UpdateTaskParams,
    WorkspaceRecord,
    WorkspaceStore,
    ZFS_STARTING_POINT_CANDIDATE_KIND,
    ZFS_STARTING_POINT_CLOSURE_KIND,
    ZfsStartingPointClosureIdentity,
    recorded_session_deletions,
    test_insert_minimal_session_row,
};

/// Schema definitions and constants.
pub use schema::*;

/// Tenant isolation types for multi-tenant database access.
pub use tenant::{
    DEFAULT_TENANT_ID, SystemContext, SystemPrivilege, TeamContext, TeamId, TenantContext, TenantId,
};

pub use active_team::{
    TeamMembershipRow, first_active_team_in_org, resolve_active_team, team_role_on,
    verify_team_membership,
};

/// VM lifecycle persistence (Cloud-VM-Adapters CV14).
pub use vm_lifecycle::{
    VmAttemptState, VmLifecycleEvent, VmLifecycleStore, VmProvisioningAttempt, apply_cv14_schema,
    open_in_memory_cv14_only,
};

/// The server's index of recorded sessions under tenancy
/// (`specs/Fleet-Session-Archive.md` §4, FSA5).
pub use chat_history::session_index::{
    IndexedTurnKind, MatchTier, PreparedSessionIndex, SessionExcerptTurn, SessionExcerptWindow,
    SessionIndexAppend, SessionIndexAppendOutcome, SessionIndexBacklogItem,
    SessionIndexBacklogScope, SessionIndexDocument, SessionIndexEntry, SessionIndexExcerpt,
    SessionIndexHit, SessionIndexMetadata, SessionIndexQuery, SessionIndexSearch,
};
/// Encrypted and `zstd`-compressed chat & coding session history store, `.ahr`
/// archive encryption at rest, search over the decrypted sessions, and
/// background backfill cursor state machine
/// ([`specs/Encrypted-Chat-History-Database.md`]).
pub use chat_history::{
    AHRC_MAGIC, AHRE_MAGIC, BackfillCursor, BackfillSweepPlan, BackfillSyncPlanner, ChatAeadCipher,
    ChatCitation, ChatConversationPayload, ChatHistoryError, ChatHistoryKeyHierarchy,
    ChatHistoryResult, ChatOrigin, ChatOriginFilter, ChatRole, ChatSearchHit, ChatSearchQuery,
    ChatSessionAccount, ChatSessionSummary, ChatSourceCapture, ChatStorageTotals, ChatSurface,
    ChatTurn, CodingSessionIndexInput, DecryptedChatSession, EncryptedChatHistoryStore,
    INFO_AHR_ARCHIVE, INFO_AHR_DEK, ProviderThreadSummary, SessionKind, SessionKindFilter,
    UpsertChatSessionRequest, compress_and_encrypt_bytes, decrypt_ahr_archive_or_passthrough,
    decrypt_and_decompress_bytes, encrypt_ahr_archive, hmac_sha256,
    load_or_provision_keychain_master_key,
};
/// Structured history filters and value facets (`GET /api/v1/chat-history/sessions`
/// and `/facets`, §7.1 of `specs/Encrypted-Chat-History-Database.md`).
pub use chat_history::{
    ChatHistoryFacetValue, ChatHistoryFacets, ChatHistoryFilter, ChatHistoryHasFeature,
    ChatHistoryScopedFacetValue, ChatModelFacetCache, ChatOriginKind, ChatSessionRowDecryptor,
    ChatStructuredSearchHit, EncryptedSessionRow,
};
/// The tenant and member of the chat history's sync state, and its hosted
/// owner policy (FSA12, `specs/Encrypted-Chat-History-Database.md`
/// "Tenant-scoped history"; `specs/Hosted-Tenant-Isolation.md`).
pub use chat_history::{
    HISTORY_CONTENT_TABLES, HOSTED_HISTORY_OWNER_POLICY, HistoryScope, SINGLE_OWNER_PRINCIPAL,
    SINGLE_USER_OWNER, SYNC_STATE_TABLES, TENANT_WIDE_OWNER, history_relation_holds_tenant_rows,
    hosted_history_owner_predicate, hosted_history_owner_predicate_deparsed,
    hosted_history_owner_predicate_of, is_hosted_history_owner_relation,
};

/// Where the chat history master key lives and how it is loaded (OS store
/// first, no fallback key; `specs/Encrypted-Chat-History-Database.md`
/// § "Key storage").
pub use chat_history_keys::{
    ChatHistoryKeySource, ChatHistoryKeyStorage, ChatHistoryMasterKeyLoader, KeyStorePlatform,
    KeyStoreSource, KeystoreInteraction, TEST_INJECTED_KEYS_DIR_ENV, TEST_ISOLATED_OS_STORE_ENV,
    TEST_RUN_MARKER_ENVS, TestKeyCustody, UnavailableKeySource, read_master_key_file,
};

#[cfg(test)]
mod integration_tests {
    use super::*;

    /// Test creating an in-memory SQLite database and performing basic operations.
    #[tokio::test]
    async fn test_sqlite_backend_crud() {
        // Create in-memory SQLite database
        let db = Database::open_in_memory().await.unwrap();
        assert_eq!(db.backend(), DatabaseBackend::Sqlite);

        // Test task CRUD operations
        let tenant_ctx = TenantContext::default();
        let task_store = TaskStore::new(db.pool(), &tenant_ctx);

        // Create a task
        let create_params = CreateTaskParams {
            id: Some(TaskId("test-task-1".to_string())),
            prompt: "Test task prompt".to_string(),
            workspace_path: Some("/tmp/test".to_string()),
            created_by_user_id: None,
        };
        let created_task = task_store.create(&create_params).await.unwrap();
        assert_eq!(created_task.id.0, "test-task-1");
        assert_eq!(created_task.prompt, "Test task prompt");
        assert_eq!(created_task.status, "pending");

        // Read the task
        let retrieved_task = task_store
            .get(&TaskId("test-task-1".to_string()))
            .await
            .unwrap()
            .expect("Task should exist");
        assert_eq!(retrieved_task.id, created_task.id);
        assert_eq!(retrieved_task.prompt, created_task.prompt);

        // Update the task
        let update_params = UpdateTaskParams {
            status: Some("running".to_string()),
            workspace_path: None,
        };
        let updated_task = task_store
            .update(&TaskId("test-task-1".to_string()), &update_params)
            .await
            .unwrap();
        assert_eq!(updated_task.status, "running");

        // List tasks
        let filter = TaskFilter {
            status: Some("running".to_string()),
            ..Default::default()
        };
        let tasks = task_store.list(&filter).await.unwrap();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].id.0, "test-task-1");

        // Delete the task
        task_store.delete(&TaskId("test-task-1".to_string())).await.unwrap();
        let deleted_task = task_store.get(&TaskId("test-task-1".to_string())).await.unwrap();
        assert!(deleted_task.is_none());
    }

    /// Test that migrations are applied correctly on a fresh database.
    #[tokio::test]
    async fn test_migration_sqlite() {
        // Create in-memory SQLite database (migrations run automatically)
        let db = Database::open_in_memory().await.unwrap();

        // Verify that key tables exist by attempting to query them
        let tenant_ctx = TenantContext::default();
        let task_store = TaskStore::new(db.pool(), &tenant_ctx);
        let tasks = task_store
            .list(&TaskFilter {
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(tasks.len(), 0); // Should be empty but queryable

        let session_store = SessionStore::new(db.pool(), &tenant_ctx);
        let sessions = session_store.list().await.unwrap();
        assert_eq!(sessions.len(), 0); // Should be empty but queryable

        let repo_store = RepoStore::new(db.pool(), &tenant_ctx);
        let repos = repo_store.list().await.unwrap();
        assert_eq!(repos.len(), 0); // Should be empty but queryable

        let cloud_image_intent_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM cloud_image_intents")
                .fetch_one(db.pool())
                .await
                .unwrap();
        assert_eq!(cloud_image_intent_count, 0);
    }

    /// Test session CRUD operations.
    #[tokio::test]
    async fn test_session_store() {
        let db = Database::open_in_memory().await.unwrap();
        let tenant_ctx = TenantContext::default();
        let session_store = SessionStore::new(db.pool(), &tenant_ctx);

        // Create required foreign key references first
        // 1. Create a task
        let task_store = TaskStore::new(db.pool(), &tenant_ctx);
        let task_params = CreateTaskParams {
            id: Some(TaskId("test-task-1".to_string())),
            prompt: "Test task".to_string(),
            workspace_path: None,
            created_by_user_id: None,
        };
        task_store.create(&task_params).await.unwrap();

        // 2. Create an agent
        let agent_store = AgentStore::new(db.pool(), &tenant_ctx);
        let agent = AgentRecord {
            id: 0, // Will be auto-incremented to 1
            name: "test-agent".to_string(),
            version: "1.0".to_string(),
            metadata: None,
        };
        let agent_id = agent_store.insert(&agent).await.unwrap();

        // 3. Create a runtime
        let runtime_store = RuntimeStore::new(db.pool(), &tenant_ctx);
        let runtime = RuntimeRecord {
            id: 0, // Will be auto-incremented to 1
            type_: "local".to_string(),
            devcontainer_path: None,
            metadata: None,
        };
        let runtime_id = runtime_store.insert(&runtime).await.unwrap();

        // Now create a session with valid foreign key references
        let session = SessionRecord {
            id: "test-session-1".to_string(),
            task_id: Some("test-task-1".to_string()),
            role: Some("implementation".to_string()),
            project_id: Some("project-db-monitoring".to_string()),
            repo_id: None,
            workspace_id: None,
            agent_id: Some(agent_id),
            runtime_id: Some(runtime_id),
            multiplexer_kind: None,
            mux_session: None,
            mux_window: None,
            pane_left: None,
            pane_right: None,
            pid_agent: None,
            status: "running".to_string(),
            log_path: None,
            workspace_path: None,
            started_at: chrono::Utc::now().to_rfc3339(),
            ended_at: None,
            agent_config: None,
            runtime_config: None,
            parent_session_ids: None,
            continues_from: None,
            forked_from_session_id: None,
            forked_from_moment_id: None,
            forked_from_snapshot_id: None,
            agentharborfs_branch_id: None,
            base_snapshot_id: None,
            head_snapshot_id: None,
            starting_point_selection_kind: None,
            starting_point_artifact_identity: None,
            starting_point_fallback_reason: None,
            associated_account: None,
            associated_provider: None,
            account_lineage: Vec::new(),
            effective_allowed_providers: None,
            effective_allowed_accounts: None,
            history_exposed_repositories: Vec::new(),
            priority: Default::default(),
            origin_front_end: Default::default(),
            workspace_facts: None,
            governing_data_sources: Vec::new(),
        };
        session_store.insert(&session).await.unwrap();

        // Read the session
        let retrieved = session_store
            .get("test-session-1")
            .await
            .unwrap()
            .expect("Session should exist");
        assert_eq!(retrieved.id, "test-session-1");
        assert_eq!(retrieved.status, "running");
        assert_eq!(retrieved.role.as_deref(), Some("implementation"));
        assert_eq!(
            retrieved.project_id.as_deref(),
            Some("project-db-monitoring")
        );

        // Update session status
        session_store
            .update_status(
                "test-session-1",
                "completed",
                Some(&chrono::Utc::now().to_rfc3339()),
            )
            .await
            .unwrap();

        let updated = session_store
            .get("test-session-1")
            .await
            .unwrap()
            .expect("Session should exist");
        assert_eq!(updated.status, "completed");
        assert_eq!(updated.role.as_deref(), Some("implementation"));
        assert_eq!(updated.project_id.as_deref(), Some("project-db-monitoring"));
        assert!(updated.ended_at.is_some());

        let mut replaced = updated.clone();
        replaced.status = "running".to_string();
        replaced.ended_at = None;
        replaced.role = Some("reviewer".to_string());
        replaced.project_id = Some("project-db-monitoring-updated".to_string());
        session_store.update(&replaced).await.unwrap();

        let replaced = session_store
            .get("test-session-1")
            .await
            .unwrap()
            .expect("Session should exist after full update");
        assert_eq!(replaced.status, "running");
        assert_eq!(replaced.role.as_deref(), Some("reviewer"));
        assert_eq!(
            replaced.project_id.as_deref(),
            Some("project-db-monitoring-updated")
        );
        assert!(replaced.ended_at.is_none());
    }

    /// Test repository store operations.
    #[tokio::test]
    async fn test_repo_store() {
        let db = Database::open_in_memory().await.unwrap();
        let tenant_ctx = TenantContext::default();
        let repo_store = RepoStore::new(db.pool(), &tenant_ctx);

        // Create a repository
        let repo = RepoRecord {
            id: 0, // Will be auto-incremented
            vcs: "git".to_string(),
            root_path: Some("/tmp/test-repo".to_string()),
            remote_url: Some("https://github.com/test/repo.git".to_string()),
            default_branch: Some("main".to_string()),
            created_at: chrono::Utc::now().to_rfc3339(),
        };
        let repo_id = repo_store.insert(&repo).await.unwrap();
        assert!(repo_id > 0);

        // Read by ID
        let retrieved = repo_store.get_by_id(repo_id).await.unwrap().expect("Repo should exist");
        assert_eq!(retrieved.vcs, "git");

        // Read by root path
        let by_path = repo_store
            .get_by_root_path("/tmp/test-repo")
            .await
            .unwrap()
            .expect("Repo should exist");
        assert_eq!(by_path.id, repo_id);
    }

    /// Test audit event store operations (M10 milestone).
    #[tokio::test]
    async fn test_audit_event_store() {
        let db = Database::open_in_memory().await.unwrap();
        let tenant_ctx = TenantContext::default();
        let audit_store = AuditEventStore::new(db.pool(), &tenant_ctx);

        // Create an audit event
        let params = CreateAuditEventParams {
            session_id: Some("test-session".to_string()),
            timestamp: chrono::Utc::now().timestamp(),
            event_type: AuditEventType::FsAccessDecision,
            path: "/etc/passwd".to_string(),
            operation: FsOperation::Read,
            pid: 1234,
            allowed: false,
            reason: Some("Blacklisted path".to_string()),
            details: None,
        };
        let event = audit_store.create(&params).await.unwrap();
        let event_id = event.id;
        assert!(event_id.0 > 0);

        // Read the event
        let retrieved = audit_store.get(event_id).await.unwrap().expect("Event should exist");
        assert_eq!(retrieved.path, "/etc/passwd");
        assert!(!retrieved.allowed);

        // List events with filter
        let filter = AuditEventFilter {
            session_id: Some("test-session".to_string()),
            denied_only: true,
            ..Default::default()
        };
        let events = audit_store.list(&filter).await.unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].path, "/etc/passwd");

        // Get statistics
        let stats = audit_store.stats().await.unwrap();
        assert_eq!(stats.total_events, 1);
        assert_eq!(stats.denied_events, 1);
        assert_eq!(stats.allowed_events, 0);
    }

    /// Test database backend detection from URL.
    #[test]
    fn test_backend_detection_from_url() {
        assert_eq!(
            DatabaseBackend::from_url("sqlite::memory:"),
            Some(DatabaseBackend::Sqlite)
        );
        assert_eq!(
            DatabaseBackend::from_url("sqlite:./db.sqlite"),
            Some(DatabaseBackend::Sqlite)
        );
        assert_eq!(
            DatabaseBackend::from_url("postgres://localhost/db"),
            Some(DatabaseBackend::Postgres)
        );
        assert_eq!(
            DatabaseBackend::from_url("postgresql://user:pass@host:5432/db"),
            Some(DatabaseBackend::Postgres)
        );
        assert_eq!(DatabaseBackend::from_url("invalid://"), None);
        assert_eq!(DatabaseBackend::from_url("mysql://localhost/db"), None);
    }

    /// Test pool configuration validation.
    #[test]
    fn test_pool_config_validation() {
        // Valid configuration
        let config = PoolConfig::default();
        assert!(config.validate().is_ok());

        // Invalid: max_connections is 0
        let config = PoolConfig {
            max_connections: 0,
            ..Default::default()
        };
        assert!(config.validate().is_err());

        // Invalid: min_connections > max_connections
        let config = PoolConfig {
            min_connections: 10,
            max_connections: 5,
            ..Default::default()
        };
        assert!(config.validate().is_err());

        // Invalid: connect_timeout is 0
        let config = PoolConfig {
            connect_timeout: 0,
            ..Default::default()
        };
        assert!(config.validate().is_err());
    }

    // =========================================================================
    // Starting Point Store Tests (M7 — Session Starting Points)
    // =========================================================================

    /// Helper: build a `CreateStartingPointParams` with sensible defaults.
    fn make_starting_point_params(
        id: &str,
        kind: &str,
        repo_url: &str,
        commit: &str,
    ) -> CreateStartingPointParams {
        CreateStartingPointParams {
            id: Some(id.to_string()),
            kind: kind.to_string(),
            repo_url: repo_url.to_string(),
            base_commit: commit.to_string(),
            working_copy_patch: None,
            storage_json: serde_json::json!({
                "FsSnapshot": {
                    "snapshot_id": format!("snap-{id}"),
                    "provider_kind": "Btrfs",
                    "snapshot_meta": {}
                }
            })
            .to_string(),
            disk_usage_bytes: 1024,
            creation_duration_ms: 500,
            artifact: None,
        }
    }

    /// Test: Insert and retrieve a starting point from the database.
    #[tokio::test]
    async fn test_db_starting_point_insert() {
        let db = Database::open_in_memory().await.unwrap();
        let tenant_ctx = TenantContext::default();
        let store = StartingPointStore::new(db.pool(), &tenant_ctx);

        let params = CreateStartingPointParams {
            id: Some("sp-001".to_string()),
            kind: "clean-clone".to_string(),
            repo_url: "https://github.com/test/repo.git".to_string(),
            base_commit: "abc123".to_string(),
            working_copy_patch: Some(b"diff --git a/foo".to_vec()),
            storage_json: serde_json::json!({
                "FsSnapshot": {
                    "snapshot_id": "snap-1",
                    "provider_kind": "Btrfs",
                    "snapshot_meta": {"pool": "tank"}
                }
            })
            .to_string(),
            disk_usage_bytes: 4096,
            creation_duration_ms: 1200,
            artifact: None,
        };

        let record = store.insert(&params).await.unwrap();

        assert_eq!(record.id, "sp-001");
        assert_eq!(record.kind, "clean-clone");
        assert_eq!(record.repo_url, "https://github.com/test/repo.git");
        assert_eq!(record.base_commit, "abc123");
        assert_eq!(
            record.working_copy_patch,
            Some(b"diff --git a/foo".to_vec())
        );
        assert!(record.storage_json.contains("snap-1"));
        assert_eq!(record.disk_usage_bytes, 4096);
        assert_eq!(record.creation_duration_ms, 1200);
        assert_eq!(record.status, "active");
        assert!(record.tombstoned_at.is_none());

        // Verify we can retrieve the same record via get()
        let fetched = store.get("sp-001").await.unwrap().expect("record should exist");
        assert_eq!(fetched.id, record.id);
        assert_eq!(fetched.base_commit, "abc123");
    }

    /// Test: Persist and retrieve image-backed artifact metadata.
    #[tokio::test]
    async fn test_db_starting_point_artifact_insert() {
        let db = Database::open_in_memory().await.unwrap();
        let tenant_ctx = TenantContext::default();
        let store = StartingPointStore::new(db.pool(), &tenant_ctx);

        let artifact_json = serde_json::json!({
            "id": "sp-artifact-sha256-test",
            "kind": "oci-image",
            "parent_layer": "sp-artifact-parent",
            "recipe_cache_key": "recipe-linux-x86_64-v1",
            "resolved_source_commit": "feedface",
            "source_ref": "refs/heads/main",
            "execution_environment": {
                "kind": "devcontainer",
                "name": "default-devcontainer"
            },
            "architecture": {
                "os": "linux",
                "arch": "x86_64"
            },
            "provider_native_artifact_ref": {
                "provider": "oci",
                "reference": "registry.example.com/acme/repo:feedface",
                "metadata": {
                    "digest": "sha256:abcdef"
                }
            },
            "size_bytes": 123456,
            "build_duration": 9876,
            "created_at": "2026-06-30T12:00:00Z",
            "use_count": 2,
            "retention_class": "cache"
        })
        .to_string();

        let params = CreateStartingPointParams {
            id: Some("sp-artifact-row".to_string()),
            kind: "clean-build".to_string(),
            repo_url: "https://github.com/test/repo.git".to_string(),
            base_commit: "feedface".to_string(),
            working_copy_patch: None,
            storage_json: r#"{"type":"fs-snapshot","snapshot_id":"snap-artifact","provider_kind":"git","snapshot_meta":{}}"#.to_string(),
            disk_usage_bytes: 123456,
            creation_duration_ms: 9876,
            artifact: Some(CreateStartingPointArtifactParams {
                artifact_json,
                artifact_kind: "oci-image".to_string(),
                artifact_identity: "sp-artifact-sha256-test".to_string(),
                parent_artifact_identity: Some("sp-artifact-parent".to_string()),
                recipe_cache_key: Some("recipe-linux-x86_64-v1".to_string()),
                resolved_source_commit: "feedface".to_string(),
                source_ref: Some("refs/heads/main".to_string()),
                execution_environment_json:
                    r#"{"kind":"devcontainer","name":"default-devcontainer"}"#.to_string(),
                architecture_json: r#"{"os":"linux","arch":"x86_64"}"#.to_string(),
                provider_artifact_ref_json:
                    r#"{"provider":"oci","reference":"registry.example.com/acme/repo:feedface","metadata":{"digest":"sha256:abcdef"}}"#.to_string(),
                artifact_size_bytes: 123456,
                artifact_build_duration_ms: 9876,
                artifact_created_at: "2026-06-30T12:00:00+00:00".to_string(),
                artifact_last_used_at: Some("2026-06-30T12:30:00+00:00".to_string()),
                artifact_use_count: 2,
                retention_class: "cache".to_string(),
            }),
        };

        let record = store.insert(&params).await.unwrap();

        assert_eq!(record.artifact_kind.as_deref(), Some("oci-image"));
        assert_eq!(
            record.artifact_identity.as_deref(),
            Some("sp-artifact-sha256-test")
        );
        assert_eq!(
            record.parent_artifact_identity.as_deref(),
            Some("sp-artifact-parent")
        );
        assert_eq!(
            record.recipe_cache_key.as_deref(),
            Some("recipe-linux-x86_64-v1")
        );
        assert_eq!(record.resolved_source_commit.as_deref(), Some("feedface"));
        assert_eq!(record.source_ref.as_deref(), Some("refs/heads/main"));
        assert_eq!(record.artifact_size_bytes, Some(123456));
        assert_eq!(record.artifact_build_duration_ms, Some(9876));
        assert_eq!(
            record.artifact_created_at.as_deref(),
            Some("2026-06-30T12:00:00+00:00")
        );
        assert_eq!(
            record.artifact_last_used_at.as_deref(),
            Some("2026-06-30T12:30:00+00:00")
        );
        assert_eq!(record.artifact_use_count, Some(2));
        assert_eq!(record.retention_class.as_deref(), Some("cache"));
        assert!(record.artifact_json.as_deref().unwrap().contains("oci-image"));
        assert!(record.execution_environment_json.as_deref().unwrap().contains("devcontainer"));
        assert!(record.architecture_json.as_deref().unwrap().contains("x86_64"));
        assert!(
            record
                .provider_artifact_ref_json
                .as_deref()
                .unwrap()
                .contains("registry.example.com")
        );
    }

    /// Test: Successful Layer-3 image builds are durable artifact records.
    #[tokio::test]
    async fn test_layer3_project_image_recorded_in_artifact_store() {
        use ah_domain_types::starting_point::{
            StartingPointArchitecture, StartingPointArtifactKind,
            StartingPointExecutionEnvironment, StartingPointExecutionEnvironmentKind,
        };

        let temp = tempfile::tempdir().unwrap();
        let log_path = temp.path().join("test_layer3_project_image_recorded_in_artifact_store.log");
        let db = Database::open_in_memory().await.unwrap();
        let tenant_ctx = TenantContext::default();
        let store = StartingPointStore::new(db.pool(), &tenant_ctx);
        let created_at = chrono::DateTime::parse_from_rfc3339("2026-06-30T12:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);

        let params = RecordLayer3ProjectImageArtifactParams {
            repo_url: "https://github.com/agent-harbor/agent-harbor.git".to_string(),
            resolved_source_commit: "1111111111111111111111111111111111111111".to_string(),
            source_ref: Some("refs/heads/dev".to_string()),
            recipe_cache_key:
                "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string(),
            recipe_name: "agent-harbor".to_string(),
            recipe_toml: "[recipe]\nname = \"agent-harbor\"\n".to_string(),
            source_materialization:
                ah_domain_types::starting_point::StartingPointSourceMaterialization::DependencyInputsOnly,
            parent_base_image: "agent-harbor-agents-base-nixos:latest".to_string(),
            parent_base_image_digest: "sha256:parent-base".to_string(),
            artifact_kind: StartingPointArtifactKind::OciImage,
            provider: "oci".to_string(),
            provider_reference: "ah-linux-nixos-24.11-agent-harbor:layer3-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string(),
            execution_environment: StartingPointExecutionEnvironment {
                kind: StartingPointExecutionEnvironmentKind::Devcontainer,
                name: "default-devcontainer".to_string(),
            },
            architecture: StartingPointArchitecture {
                os: "linux".to_string(),
                arch: "x86_64".to_string(),
                variant: None,
            },
            size_bytes: 20_000,
            actual_size_bytes: Some(12_000),
            logical_size_bytes: Some(20_000),
            build_duration: std::time::Duration::from_millis(1500),
            created_at,
        };

        let record = store.record_layer3_project_image_artifact(&params).await.unwrap();
        std::fs::write(
            &log_path,
            format!(
                "record_id={}\nartifact_identity={:?}\n",
                record.id, record.artifact_identity
            ),
        )
        .unwrap();

        assert_eq!(record.kind, "clean-build");
        assert_eq!(record.repo_url, params.repo_url);
        assert_eq!(record.base_commit, params.resolved_source_commit);
        assert_eq!(
            record.recipe_cache_key.as_deref(),
            Some(params.recipe_cache_key.as_str())
        );
        assert_eq!(
            record
                .parent_artifact_identity
                .as_deref()
                .map(|value| value.starts_with("sp-artifact-sha256-")),
            Some(true)
        );
        let artifact_json: serde_json::Value =
            serde_json::from_str(record.artifact_json.as_deref().unwrap()).unwrap();
        assert_eq!(artifact_json["kind"], "oci-image");
        assert_eq!(artifact_json["actual_size_bytes"], 12_000);
        assert_eq!(artifact_json["logical_size_bytes"], 20_000);
        assert_eq!(
            artifact_json["provider_native_artifact_ref"]["metadata"]["parent_base_image"],
            "agent-harbor-agents-base-nixos:latest"
        );
        assert_eq!(
            artifact_json["provider_native_artifact_ref"]["metadata"]["parent_base_image_digest"],
            "sha256:parent-base"
        );
        assert_eq!(
            artifact_json["provider_native_artifact_ref"]["metadata"]["recipe_toml"],
            params.recipe_toml
        );
        assert_eq!(
            artifact_json["source_materialization"],
            "dependency-inputs-only"
        );
        assert_eq!(
            artifact_json["provider_native_artifact_ref"]["metadata"]["immutable_reference"],
            "content-addressed-v1"
        );
        assert_eq!(record.artifact_size_bytes, Some(20_000));

        let mut source_only_rebuild = params.clone();
        source_only_rebuild.resolved_source_commit =
            "2222222222222222222222222222222222222222".to_string();
        source_only_rebuild.source_ref = Some("refs/heads/feature".to_string());
        source_only_rebuild.recipe_toml =
            "[recipe]\nname = \"agent-harbor\"\n[[layer4.stage]]\nname = \"source-only\"\nscript = \"source-only.sh\"\n"
                .to_string();
        let repeated =
            store.record_layer3_project_image_artifact(&source_only_rebuild).await.unwrap();
        assert_eq!(
            repeated.id,
            record.id,
            "source-only builds must reuse one dependency artifact identity; log={}",
            log_path.display()
        );
        assert_eq!(
            repeated.resolved_source_commit,
            Some(params.resolved_source_commit.clone()),
            "idempotent recording must not overwrite the original immutable provenance; log={}",
            log_path.display()
        );
        let selected = store
            .find_by_recipe_cache_key(&params.repo_url, &params.recipe_cache_key, 100)
            .await
            .unwrap();
        assert_eq!(
            selected.iter().map(|item| item.id.as_str()).collect::<Vec<_>>(),
            vec![record.id.as_str()],
            "dependency-key lookup must be bounded to the one immutable record; log={}",
            log_path.display()
        );
    }

    /// Test: Successful Layer-4 image builds record the immutable commit and
    /// parent artifact identity.
    #[tokio::test]
    async fn test_layer4_builder_records_commit_and_parent_layer() {
        use ah_domain_types::starting_point::{
            StartingPointArchitecture, StartingPointArtifactKind,
            StartingPointExecutionEnvironment, StartingPointExecutionEnvironmentKind,
        };

        let temp = tempfile::tempdir().unwrap();
        let log_path = temp.path().join("test_layer4_builder_records_commit_and_parent_layer.log");
        let db = Database::open_in_memory().await.unwrap();
        let tenant_ctx = TenantContext::default();
        let store = StartingPointStore::new(db.pool(), &tenant_ctx);
        let created_at = chrono::DateTime::parse_from_rfc3339("2026-06-30T13:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);

        let params = RecordLayer4BranchStartingPointArtifactParams {
            repo_url: "https://github.com/agent-harbor/agent-harbor.git".to_string(),
            resolved_source_commit: "1234567890abcdef".to_string(),
            source_ref: Some("refs/heads/feature".to_string()),
            recipe_cache_key: "materialization-key-layer4".to_string(),
            recipe_name: "agent-harbor".to_string(),
            mode: "clean".to_string(),
            parent_artifact_identity: "sp-artifact-sha256-layer3-parent".to_string(),
            artifact_kind: StartingPointArtifactKind::LocalVmImage,
            provider: "qemu".to_string(),
            provider_reference: "ah-linux-agent-harbor-startingpoint-1234567".to_string(),
            provider_metadata: std::collections::BTreeMap::from([
                (
                    "targetRestUrl".to_string(),
                    "http://127.0.0.1:49170".to_string(),
                ),
                (
                    "targetWorkspaceIdentity".to_string(),
                    "/workspace".to_string(),
                ),
            ]),
            execution_environment: StartingPointExecutionEnvironment {
                kind: StartingPointExecutionEnvironmentKind::LocalVm,
                name: "qemu".to_string(),
            },
            architecture: StartingPointArchitecture {
                os: "linux".to_string(),
                arch: "x86_64".to_string(),
                variant: None,
            },
            size_bytes: 30_000,
            actual_size_bytes: Some(18_000),
            logical_size_bytes: Some(30_000),
            build_duration: std::time::Duration::from_millis(2500),
            created_at,
        };

        let record = store.record_layer4_branch_starting_point_artifact(&params).await.unwrap();
        std::fs::write(
            &log_path,
            format!(
                "record_id={}\nartifact_identity={:?}\nparent={:?}\n",
                record.id, record.artifact_identity, record.parent_artifact_identity
            ),
        )
        .unwrap();

        assert_eq!(record.kind, "clean-build");
        assert_eq!(record.base_commit, params.resolved_source_commit);
        assert_eq!(
            record.resolved_source_commit.as_deref(),
            Some(params.resolved_source_commit.as_str())
        );
        assert_eq!(
            record.parent_artifact_identity.as_deref(),
            Some(params.parent_artifact_identity.as_str())
        );
        assert_eq!(
            record.recipe_cache_key.as_deref(),
            Some(params.recipe_cache_key.as_str())
        );
        assert_eq!(record.artifact_kind.as_deref(), Some("local-vm-image"));
        assert_eq!(record.artifact_size_bytes, Some(30_000));

        let storage: serde_json::Value =
            serde_json::from_str(&record.storage_json).expect("storage JSON parses");
        assert_eq!(storage["layer"], 4);
        assert_eq!(
            storage["parent_artifact_identity"],
            params.parent_artifact_identity.as_str()
        );

        let artifact_json: serde_json::Value =
            serde_json::from_str(record.artifact_json.as_deref().unwrap()).unwrap();
        assert_eq!(
            artifact_json["resolved_source_commit"],
            params.resolved_source_commit.as_str()
        );
        assert_eq!(
            artifact_json["provider_native_artifact_ref"]["metadata"]["layer"],
            "4"
        );
        assert_eq!(
            artifact_json["provider_native_artifact_ref"]["metadata"]["mode"],
            "clean"
        );
        assert_eq!(
            artifact_json["provider_native_artifact_ref"]["metadata"]["targetRestUrl"],
            "http://127.0.0.1:49170"
        );
        assert_eq!(
            artifact_json["provider_native_artifact_ref"]["metadata"]["targetWorkspaceIdentity"],
            "/workspace"
        );

        let repeated = store.record_layer4_branch_starting_point_artifact(&params).await.unwrap();
        assert_eq!(
            repeated.id,
            record.id,
            "recording the same Layer-4 artifact twice must be idempotent; log={}",
            log_path.display()
        );
    }

    /// Test: Caller-supplied Layer-4 provider metadata can add access-point
    /// metadata, but cannot override authoritative structural metadata.
    #[tokio::test]
    async fn test_layer4_provider_metadata_cannot_override_structural_keys() {
        use ah_domain_types::starting_point::{
            StartingPointArchitecture, StartingPointArtifactKind,
            StartingPointExecutionEnvironment, StartingPointExecutionEnvironmentKind,
        };

        let temp = tempfile::tempdir().unwrap();
        let log_path = temp
            .path()
            .join("test_layer4_provider_metadata_cannot_override_structural_keys.log");
        let db = Database::open_in_memory().await.unwrap();
        let tenant_ctx = TenantContext::default();
        let store = StartingPointStore::new(db.pool(), &tenant_ctx);
        let created_at = chrono::DateTime::parse_from_rfc3339("2026-06-30T13:10:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);

        let params = RecordLayer4BranchStartingPointArtifactParams {
            repo_url: "https://github.com/agent-harbor/agent-harbor.git".to_string(),
            resolved_source_commit: "fedcba0987654321".to_string(),
            source_ref: Some("refs/heads/provider-metadata".to_string()),
            recipe_cache_key: "materialization-key-layer4-metadata".to_string(),
            recipe_name: "agent-harbor".to_string(),
            mode: "clean".to_string(),
            parent_artifact_identity: "sp-artifact-sha256-layer3-parent".to_string(),
            artifact_kind: StartingPointArtifactKind::LocalVmImage,
            provider: "qemu".to_string(),
            provider_reference: "ah-linux-agent-harbor-startingpoint-metadata".to_string(),
            provider_metadata: std::collections::BTreeMap::from([
                ("layer".to_string(), "caller-layer".to_string()),
                ("recipe_name".to_string(), "caller-recipe".to_string()),
                ("mode".to_string(), "caller-mode".to_string()),
                (
                    "parent_artifact_identity".to_string(),
                    "caller-parent".to_string(),
                ),
                (
                    "targetRestUrl".to_string(),
                    "http://127.0.0.1:49170".to_string(),
                ),
            ]),
            execution_environment: StartingPointExecutionEnvironment {
                kind: StartingPointExecutionEnvironmentKind::LocalVm,
                name: "qemu".to_string(),
            },
            architecture: StartingPointArchitecture {
                os: "linux".to_string(),
                arch: "x86_64".to_string(),
                variant: None,
            },
            size_bytes: 30_000,
            actual_size_bytes: Some(18_000),
            logical_size_bytes: Some(30_000),
            build_duration: std::time::Duration::from_millis(2500),
            created_at,
        };

        let record = store.record_layer4_branch_starting_point_artifact(&params).await.unwrap();
        let artifact_json: serde_json::Value =
            serde_json::from_str(record.artifact_json.as_deref().unwrap()).unwrap();
        let metadata = &artifact_json["provider_native_artifact_ref"]["metadata"];

        assert_eq!(metadata["layer"], "4");
        assert_eq!(metadata["recipe_name"], "agent-harbor");
        assert_eq!(metadata["mode"], "clean");
        assert_eq!(
            metadata["parent_artifact_identity"],
            "sp-artifact-sha256-layer3-parent"
        );
        assert_eq!(metadata["targetRestUrl"], "http://127.0.0.1:49170");

        std::fs::write(
            &log_path,
            format!(
                "record_id={}\nartifact_identity={}\nlog_path={}\n",
                record.id,
                record.artifact_identity.unwrap_or_default(),
                log_path.display()
            ),
        )
        .unwrap();
    }

    /// Test: Find starting points by repository URL and commit.
    #[tokio::test]
    async fn test_db_starting_point_find_by_commit() {
        let db = Database::open_in_memory().await.unwrap();
        let tenant_ctx = TenantContext::default();
        let store = StartingPointStore::new(db.pool(), &tenant_ctx);

        let repo = "https://github.com/test/repo.git";
        let commit_a = "aaa111";
        let commit_b = "bbb222";

        // Insert two records for the same repo+commit but different kinds
        store
            .insert(&make_starting_point_params(
                "sp-a1",
                "clean-clone",
                repo,
                commit_a,
            ))
            .await
            .unwrap();
        store
            .insert(&make_starting_point_params(
                "sp-a2", "dirty", repo, commit_a,
            ))
            .await
            .unwrap();
        // Insert one record for a different commit
        store
            .insert(&make_starting_point_params(
                "sp-b1",
                "clean-build",
                repo,
                commit_b,
            ))
            .await
            .unwrap();

        // Find all starting points for commit_a — should return 2
        let results = store
            .find_by_commit(repo, commit_a, &StartingPointFilter::default())
            .await
            .unwrap();
        assert_eq!(results.len(), 2);

        // Find only "dirty" kind for commit_a — should return 1
        let results = store
            .find_by_commit(
                repo,
                commit_a,
                &StartingPointFilter {
                    kind: Some("dirty".to_string()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].kind, "dirty");

        // Find for commit_b — should return 1
        let results = store
            .find_by_commit(repo, commit_b, &StartingPointFilter::default())
            .await
            .unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].id, "sp-b1");

        // Find for a non-existent commit — should return 0
        let results = store
            .find_by_commit(repo, "nonexistent", &StartingPointFilter::default())
            .await
            .unwrap();
        assert!(results.is_empty());
    }

    /// Test: Delete a starting point and verify it is removed.
    #[tokio::test]
    async fn test_db_starting_point_delete() {
        let db = Database::open_in_memory().await.unwrap();
        let tenant_ctx = TenantContext::default();
        let store = StartingPointStore::new(db.pool(), &tenant_ctx);

        let repo = "https://github.com/test/repo.git";
        store
            .insert(&make_starting_point_params(
                "sp-del",
                "clean-clone",
                repo,
                "abc",
            ))
            .await
            .unwrap();

        // Verify it exists
        assert!(store.get("sp-del").await.unwrap().is_some());

        // Delete it
        store.delete("sp-del").await.unwrap();

        // Verify it is gone
        assert!(store.get("sp-del").await.unwrap().is_none());

        // Deleting a non-existent record should not error
        store.delete("sp-del").await.unwrap();
    }

    /// Test: Set tombstone on a record and verify it is marked correctly.
    #[tokio::test]
    async fn test_db_starting_point_tombstone_on_missing_snapshot() {
        let db = Database::open_in_memory().await.unwrap();
        let tenant_ctx = TenantContext::default();
        let store = StartingPointStore::new(db.pool(), &tenant_ctx);

        let repo = "https://github.com/test/repo.git";
        store
            .insert(&make_starting_point_params(
                "sp-tomb",
                "clean-build",
                repo,
                "def456",
            ))
            .await
            .unwrap();

        // Simulate snapshot-missing detection: set tombstone
        store.set_tombstone("sp-tomb").await.unwrap();

        // The record should no longer appear via the normal get() path
        assert!(store.get("sp-tomb").await.unwrap().is_none());

        // But should still be visible via get_including_tombstoned()
        let record = store
            .get_including_tombstoned("sp-tomb")
            .await
            .unwrap()
            .expect("tombstoned record should still exist");
        assert_eq!(record.status, "tombstone");
        assert!(
            record.tombstoned_at.is_some(),
            "tombstoned_at should be set"
        );
    }

    /// Test: Tombstoned records are excluded from list and find operations.
    #[tokio::test]
    async fn test_db_starting_point_tombstone_excluded_from_queries() {
        let db = Database::open_in_memory().await.unwrap();
        let tenant_ctx = TenantContext::default();
        let store = StartingPointStore::new(db.pool(), &tenant_ctx);

        let repo = "https://github.com/test/repo.git";
        let commit = "abc123";

        store
            .insert(&make_starting_point_params(
                "sp-active",
                "clean-clone",
                repo,
                commit,
            ))
            .await
            .unwrap();
        store
            .insert(&make_starting_point_params(
                "sp-tombstoned",
                "dirty",
                repo,
                commit,
            ))
            .await
            .unwrap();

        // Tombstone one record
        store.set_tombstone("sp-tombstoned").await.unwrap();

        // list_by_repo should only return the active record
        let results = store.list_by_repo(repo).await.unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].id, "sp-active");

        // find_by_commit should only return the active record
        let results = store
            .find_by_commit(repo, commit, &StartingPointFilter::default())
            .await
            .unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].id, "sp-active");

        // get() for the tombstoned record should return None
        assert!(store.get("sp-tombstoned").await.unwrap().is_none());
    }

    /// Test: Tombstoned records older than the retention period are purged.
    #[tokio::test]
    async fn test_db_starting_point_purge_expired_tombstones() {
        let db = Database::open_in_memory().await.unwrap();
        let tenant_ctx = TenantContext::default();
        let store = StartingPointStore::new(db.pool(), &tenant_ctx);

        let repo = "https://github.com/test/repo.git";

        // Insert three records
        store
            .insert(&make_starting_point_params(
                "sp-old",
                "clean-clone",
                repo,
                "a1",
            ))
            .await
            .unwrap();
        store
            .insert(&make_starting_point_params(
                "sp-recent",
                "dirty",
                repo,
                "a2",
            ))
            .await
            .unwrap();
        store
            .insert(&make_starting_point_params(
                "sp-active",
                "clean-build",
                repo,
                "a3",
            ))
            .await
            .unwrap();

        // Tombstone the first two
        store.set_tombstone("sp-old").await.unwrap();
        store.set_tombstone("sp-recent").await.unwrap();

        // Backdate the "old" tombstone to 60 days ago using raw SQL, so we can test
        // retention-based purging without waiting.
        let old_timestamp = (chrono::Utc::now() - chrono::Duration::days(60))
            .format("%Y-%m-%dT%H:%M:%S%.3fZ")
            .to_string();
        sqlx::query("UPDATE starting_points SET tombstoned_at = ? WHERE id = ?")
            .bind(&old_timestamp)
            .bind("sp-old")
            .execute(db.pool())
            .await
            .unwrap();

        // Purge tombstones older than 30 days — should remove sp-old only
        let purged = store.purge_tombstoned(30).await.unwrap();
        assert_eq!(purged, 1, "only the old tombstone should be purged");

        // sp-recent (tombstoned just now) should still exist
        let recent = store.get_including_tombstoned("sp-recent").await.unwrap();
        assert!(
            recent.is_some(),
            "recently tombstoned record should survive purge"
        );

        // sp-old should be gone
        let old = store.get_including_tombstoned("sp-old").await.unwrap();
        assert!(old.is_none(), "old tombstone should be purged");

        // sp-active should be unaffected
        let active = store.get("sp-active").await.unwrap();
        assert!(active.is_some(), "active record should be unaffected");

        // Purge with retention_days=0 should purge all remaining tombstones
        let purged_all = store.purge_tombstoned(0).await.unwrap();
        assert_eq!(
            purged_all, 1,
            "remaining tombstone (sp-recent) should be purged"
        );

        // Now no tombstoned records should remain
        let recent_after = store.get_including_tombstoned("sp-recent").await.unwrap();
        assert!(recent_after.is_none(), "all tombstones should be purged");
    }

    // =========================================================================
    // Starting Point Usage Tracking Tests (M19 — Usage Statistics)
    // =========================================================================

    /// Test: Usage statistics (`use_count`, `last_used_at`) are updated on each use.
    ///
    /// Verifies that:
    /// 1. A freshly inserted starting point has `use_count = 0` and `last_used_at = None`.
    /// 2. After `record_usage()`, `use_count` increments and `last_used_at` is populated.
    /// 3. Successive calls continue to increment `use_count`.
    #[tokio::test]
    async fn test_starting_point_usage_tracking() {
        let db = Database::open_in_memory().await.unwrap();
        let tenant_ctx = TenantContext::default();
        let store = StartingPointStore::new(db.pool(), &tenant_ctx);

        // Insert a starting point.
        let record = store
            .insert(&CreateStartingPointParams {
                id: Some("sp-usage-test".to_string()),
                kind: "clean-clone".to_string(),
                repo_url: "https://github.com/test/repo.git".to_string(),
                base_commit: "abc123".to_string(),
                working_copy_patch: None,
                storage_json: r#"{"FsSnapshot":{"snapshot_id":"snap-1","provider_kind":"Git","snapshot_meta":{}}}"#.to_string(),
                disk_usage_bytes: 1024,
                creation_duration_ms: 100,
                artifact: None,
            })
            .await
            .unwrap();

        // Initially: use_count should be 0, last_used_at should be None.
        assert_eq!(record.use_count, 0);
        assert!(record.last_used_at.is_none());

        // Record first usage.
        store.record_usage("sp-usage-test").await.unwrap();

        let after_first = store
            .get("sp-usage-test")
            .await
            .unwrap()
            .expect("record should exist after first usage");
        assert_eq!(after_first.use_count, 1);
        assert!(
            after_first.last_used_at.is_some(),
            "last_used_at should be set after first usage"
        );
        let first_used_at = after_first.last_used_at.clone().unwrap();

        // Record second usage.
        store.record_usage("sp-usage-test").await.unwrap();

        let after_second = store
            .get("sp-usage-test")
            .await
            .unwrap()
            .expect("record should exist after second usage");
        assert_eq!(after_second.use_count, 2);
        assert!(
            after_second.last_used_at.is_some(),
            "last_used_at should still be set after second usage"
        );
        // The second last_used_at should be >= the first (timestamps are monotonic).
        let second_used_at = after_second.last_used_at.unwrap();
        assert!(
            second_used_at >= first_used_at,
            "last_used_at should be monotonically non-decreasing"
        );
    }

    /// Test: Migration adds usage columns (`last_used_at`, `use_count`) correctly.
    ///
    /// Verifies that:
    /// 1. The new columns exist with correct defaults after migration.
    /// 2. The columns can be updated via `record_usage()`.
    #[tokio::test]
    async fn test_db_migration_usage_stats() {
        // Open in-memory database (this runs all migrations including the new one).
        let db = Database::open_in_memory().await.unwrap();
        let tenant_ctx = TenantContext::default();
        let store = StartingPointStore::new(db.pool(), &tenant_ctx);

        // Insert a record — the migration should have added the columns with defaults.
        let record = store
            .insert(&CreateStartingPointParams {
                id: Some("sp-migration-test".to_string()),
                kind: "clean-clone".to_string(),
                repo_url: "https://github.com/test/repo.git".to_string(),
                base_commit: "def456".to_string(),
                working_copy_patch: None,
                storage_json: r#"{"FsSnapshot":{"snapshot_id":"snap-2","provider_kind":"Git","snapshot_meta":{}}}"#.to_string(),
                disk_usage_bytes: 2048,
                creation_duration_ms: 200,
                artifact: None,
            })
            .await
            .unwrap();

        // Verify the columns exist with correct defaults.
        assert_eq!(record.use_count, 0, "use_count should default to 0");
        assert!(
            record.last_used_at.is_none(),
            "last_used_at should default to NULL"
        );

        // Verify the columns can be updated.
        store.record_usage("sp-migration-test").await.unwrap();
        let updated = store
            .get("sp-migration-test")
            .await
            .unwrap()
            .expect("record should exist after usage");
        assert_eq!(updated.use_count, 1);
        assert!(updated.last_used_at.is_some());
    }

    // =========================================================================
    // Platform Schema Migration Tests (M0 — Commercial Features Foundation)
    // =========================================================================

    /// Test: Platform schema migration applies cleanly and all tables exist
    /// with the expected columns.
    #[tokio::test]
    async fn test_db_migration_platform_schema() {
        // Database::open_in_memory() runs all migrations automatically
        let db = Database::open_in_memory().await.unwrap();

        // Helper to verify a table exists and has the expected columns
        async fn verify_table_columns(pool: &sqlx::AnyPool, table: &str, expected_cols: &[&str]) {
            use sqlx::Row;
            let rows = sqlx::query(&format!("PRAGMA table_info({})", table))
                .fetch_all(pool)
                .await
                .unwrap_or_default();

            let col_names: Vec<String> = rows.iter().map(|r| r.get::<String, _>("name")).collect();
            for expected in expected_cols {
                assert!(
                    col_names.iter().any(|n| n == expected),
                    "Table '{}' missing column '{}'. Found: {:?}",
                    table,
                    expected,
                    col_names
                );
            }
        }

        async fn verify_index_exists(pool: &sqlx::AnyPool, table: &str, expected_index: &str) {
            use sqlx::Row;
            let rows = sqlx::query(&format!("PRAGMA index_list({})", table))
                .fetch_all(pool)
                .await
                .unwrap_or_default();

            let index_names: Vec<String> =
                rows.iter().map(|r| r.get::<String, _>("name")).collect();
            assert!(
                index_names.iter().any(|name| name == expected_index),
                "Table '{}' missing index '{}'. Found: {:?}",
                table,
                expected_index,
                index_names
            );
        }

        let pool = db.pool();

        // Verify orgs table has the new platform columns
        verify_table_columns(
            pool,
            "orgs",
            &[
                "stripe_customer_id",
                "plan",
                "plan_seats_limit",
                "billing_email",
                "trial_ends_at",
            ],
        )
        .await;

        // Verify users table. M0d reconciliation: the single-column oauth
        // fields (oauth_provider/oauth_provider_id) were removed — linked
        // external identities now live in the authoritative platform-api
        // schema's dedicated `user_identities` table, not as columns here.
        verify_table_columns(
            pool,
            "users",
            &[
                "id",
                "email",
                "email_verified",
                "password_hash",
                "name",
                "avatar_url",
                "created_at",
                "updated_at",
            ],
        )
        .await;

        // Verify refresh_tokens table added by the follow-up migration
        verify_table_columns(
            pool,
            "refresh_tokens",
            &[
                "token_id",
                "user_id",
                "issued_at",
                "expires_at",
                "revoked_at",
                "replaced_by_token_id",
            ],
        )
        .await;
        verify_index_exists(pool, "refresh_tokens", "idx_refresh_tokens_user_id").await;
        verify_index_exists(pool, "refresh_tokens", "idx_refresh_tokens_expires_at").await;

        // M0d reconciliation: the commercial platform tables (org_members,
        // invitations, subscriptions, payment_methods, invoices,
        // managed_executors, executor_usage_records) are NO LONGER created by
        // the ah-local-db platform migration. They are owned exclusively by the
        // authoritative, RLS-bearing platform-api schema
        // (platform/crates/ah-platform-api/src/schema/), so there is no second
        // RLS-free definition of the same tenant tables in this store. This
        // block proves the duplicate has been retired here: none of the
        // commercial tables exist after the ah-local-db migrations run.
        async fn assert_table_absent(pool: &sqlx::AnyPool, table: &str) {
            use sqlx::Row;
            let row = sqlx::query(
                "SELECT count(*) AS c FROM sqlite_master WHERE type='table' AND name = ?",
            )
            .bind(table)
            .fetch_one(pool)
            .await
            .unwrap();
            let c: i64 = row.get("c");
            assert_eq!(
                c, 0,
                "commercial table '{}' must NOT be created by ah-local-db (it is owned by the authoritative platform-api schema)",
                table
            );
        }
        for table in [
            "org_members",
            "invitations",
            "subscriptions",
            "payment_methods",
            "invoices",
            "managed_executors",
            "executor_usage_records",
        ] {
            assert_table_absent(pool, table).await;
        }

        // The retained foundation tables (users, refresh_tokens) still accept
        // inserts.
        sqlx::query("INSERT INTO users (id, email) VALUES ('usr-001', 'test@example.com')")
            .execute(pool)
            .await
            .unwrap();

        sqlx::query(
            "INSERT INTO refresh_tokens (token_id, user_id, issued_at, expires_at) VALUES ('rt-001', 'usr-001', '2026-01-01T00:00:00Z', '2026-01-02T00:00:00Z')",
        )
        .execute(pool)
        .await
        .unwrap();

        let user_count: (i64,) =
            sqlx::query_as("SELECT COUNT(*) FROM users").fetch_one(pool).await.unwrap();
        assert_eq!(user_count.0, 1);

        let refresh_token_count: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM refresh_tokens")
            .fetch_one(pool)
            .await
            .unwrap();
        assert_eq!(refresh_token_count.0, 1);
    }

    /// Test: Migration adds the starting_points table correctly.
    #[tokio::test]
    async fn test_db_migration_starting_points() {
        // Database::open_in_memory() runs all migrations automatically.
        let db = Database::open_in_memory().await.unwrap();
        let tenant_ctx = TenantContext::default();

        // Verify the table is queryable with an empty result set
        let store = StartingPointStore::new(db.pool(), &tenant_ctx);
        let results = store.list_by_repo("https://nonexistent.example.com").await.unwrap();
        assert_eq!(results.len(), 0, "table should exist and be queryable");

        // Verify the table has the expected columns by inserting and reading back
        // all fields including optional ones.
        let params = CreateStartingPointParams {
            id: Some("migration-test-1".to_string()),
            kind: "dirty".to_string(),
            repo_url: "https://github.com/migration/test.git".to_string(),
            base_commit: "deadbeef".to_string(),
            working_copy_patch: Some(b"patch data".to_vec()),
            storage_json:
                r#"{"FsSnapshot":{"snapshot_id":"s1","provider_kind":"Zfs","snapshot_meta":{}}}"#
                    .to_string(),
            disk_usage_bytes: 999,
            creation_duration_ms: 42,
            artifact: None,
        };
        let record = store.insert(&params).await.unwrap();

        // Verify all columns roundtrip correctly
        assert_eq!(record.id, "migration-test-1");
        assert_eq!(record.kind, "dirty");
        assert_eq!(record.repo_url, "https://github.com/migration/test.git");
        assert_eq!(record.base_commit, "deadbeef");
        assert_eq!(record.working_copy_patch, Some(b"patch data".to_vec()));
        assert!(record.storage_json.contains("s1"));
        assert_eq!(record.disk_usage_bytes, 999);
        assert_eq!(record.creation_duration_ms, 42);
        assert_eq!(record.status, "active");
        assert!(record.tombstoned_at.is_none());
        // Timestamps should be valid ISO 8601 strings
        assert!(
            record.created_at.contains('T'),
            "created_at should be ISO 8601"
        );
        assert!(
            record.updated_at.contains('T'),
            "updated_at should be ISO 8601"
        );

        // Verify the CHECK constraint on `kind` by ensuring valid kinds work.
        // (Invalid kinds would fail on INSERT; we test valid values above.)
        for kind in &["clean-clone", "clean-build", "dirty"] {
            let p = make_starting_point_params(
                &format!("migration-kind-{kind}"),
                kind,
                "https://github.com/migration/test.git",
                "abc",
            );
            store.insert(&p).await.unwrap();
        }

        // Verify status CHECK constraint by confirming tombstone works
        store.set_tombstone("migration-test-1").await.unwrap();
        let tombstoned = store.get_including_tombstoned("migration-test-1").await.unwrap().unwrap();
        assert_eq!(tombstoned.status, "tombstone");
    }
}

/// Spend ledger verification (`specs/Spend-Circuit-Breakers.md`
/// § "Database Tables"; milestone M2 of
/// `milestones/2026-10-22-Spend-Circuit-Breakers.milestones.org`).
///
/// No mocks: the ledger is exercised on a real on-disk SQLite database and on
/// the ephemeral PostgreSQL that `just test-rust-package-focused` provides
/// (`scripts/with-ephemeral-postgres.sh`), and each turn's tokens and cost
/// come from the real `ah_llm_cost` usage normaliser and built-in price table.
#[cfg(test)]
mod spend_ledger_tests {
    use super::*;
    use ah_domain_types::TokenUsageSource;
    use ah_domain_types::spend::{SpendScopeKind, SpendTurnUsage, SpendWindowKind};
    use ah_llm_cost::{PriceTable, UsageBreakdown, UsageDialect, normalize_usage};

    /// 2026-11-07T10:00:00Z and 11:30:00Z: the same UTC day, ISO week
    /// (Monday 2026-11-02) and month.
    const TURN_1_AT_MS: i64 = 1_794_045_600_000;
    const TURN_2_AT_MS: i64 = 1_794_051_000_000;
    /// 2026-11-07T00:00:00Z, 2026-11-02T00:00:00Z, 2026-11-01T00:00:00Z.
    const DAY_START_MS: i64 = 1_794_009_600_000;
    const WEEK_START_MS: i64 = 1_793_577_600_000;
    const MONTH_START_MS: i64 = 1_793_491_200_000;

    /// The microdollars and tokens one key must hold.
    struct Expected {
        microdollars: u64,
        tokens: u64,
    }

    /// Turn 1: Anthropic Messages on claude-opus-5-5 with 5-minute and 1-hour
    /// cache writes. Turn 2: OpenAI Responses on gpt-5.5 with reasoning
    /// tokens. Both priced by the built-in table.
    fn turns(org: &str, run: &str) -> (SpendTurn, SpendTurn) {
        let prices = PriceTable::builtin().expect("built-in price table");

        let anthropic = normalize_usage(
            UsageDialect::AnthropicMessages,
            &serde_json::json!({
                "input_tokens": 10_000,
                "cache_read_input_tokens": 200_000,
                "cache_creation_input_tokens": 50_000,
                "cache_creation": {
                    "ephemeral_5m_input_tokens": 30_000,
                    "ephemeral_1h_input_tokens": 20_000
                },
                "output_tokens": 6_000
            }),
            TokenUsageSource::ProviderReported,
        );
        let anthropic = UsageBreakdown::from_usage(&anthropic);
        assert_eq!(
            anthropic,
            UsageBreakdown {
                uncached_input: 10_000,
                cache_read: 200_000,
                cache_write_5m: 30_000,
                cache_write_1h: 20_000,
                cache_write_default: 0,
                output: 6_000,
            }
        );

        let openai_usage = normalize_usage(
            UsageDialect::OpenAiResponses,
            &serde_json::json!({
                "input_tokens": 50_000,
                "input_tokens_details": { "cached_tokens": 40_000 },
                "output_tokens": 8_000,
                "output_tokens_details": { "reasoning_tokens": 5_000 }
            }),
            TokenUsageSource::ProviderReported,
        );
        assert_eq!(openai_usage.output_reasoning_tokens, Some(5_000));
        let openai = UsageBreakdown::from_usage(&openai_usage);
        // The 5 000 reasoning tokens are part of the 8 000 output tokens.
        assert_eq!(
            openai,
            UsageBreakdown {
                uncached_input: 10_000,
                cache_read: 40_000,
                cache_write_5m: 0,
                cache_write_1h: 0,
                cache_write_default: 0,
                output: 8_000,
            }
        );

        // claude-opus-5-5: $4 input, $20 output, reads 0.05x ($0.20), 5m
        // writes 1.25x ($5), 1h writes 2x ($8), per million tokens:
        // 0.04 + 0.04 + 0.15 + 0.16 + 0.12 = $0.51.
        let cost_1 = prices.cost_microdollars("claude-opus-5-5", &anthropic, None);
        assert_eq!(cost_1, Some(510_000));
        // gpt-5.5: $5 input, $30 output, reads 0.1x ($0.50):
        // 0.05 + 0.02 + 0.24 = $0.31.
        let cost_2 = prices.cost_microdollars("gpt-5.5", &openai, None);
        assert_eq!(cost_2, Some(310_000));

        let scopes = |session: &str| SpendTurnScopes {
            org_id: org.to_string(),
            team_id: Some(format!("platform-engineering-{run}")),
            campaign_id: Some(format!("campaign-{run}")),
            session_id: session.to_string(),
            role: format!("implementer-{run}"),
        };
        let turn = |session: &str,
                    request: &str,
                    provider: &str,
                    model: &str,
                    usage: UsageBreakdown,
                    cost: Option<u64>,
                    at_ms: i64| SpendTurn {
            scopes: scopes(session),
            request_id: request.to_string(),
            provider: provider.to_string(),
            model: model.to_string(),
            credential_account: None,
            usage: SpendTurnUsage::from(usage),
            cost_microdollars: cost,
            recorded_at_ms: at_ms,
        };
        (
            turn(
                &format!("session-a-{run}"),
                "req-1",
                "anthropic",
                "claude-opus-5-5",
                anthropic,
                cost_1,
                TURN_1_AT_MS,
            ),
            turn(
                &format!("session-b-{run}"),
                "req-2",
                "openai",
                "gpt-5.5",
                openai,
                cost_2,
                TURN_2_AT_MS,
            ),
        )
    }

    /// Every rollup row the two turns must have produced, with its exact
    /// totals: turn 1 is 510 000 microdollars and 266 000 tokens, turn 2 is
    /// 310 000 microdollars and 58 000 tokens.
    fn expected_rows(turn_1: &SpendTurn, turn_2: &SpendTurn) -> Vec<(SpendRollupKey, Expected)> {
        let one = || Expected {
            microdollars: 510_000,
            tokens: 266_000,
        };
        let two = || Expected {
            microdollars: 310_000,
            tokens: 58_000,
        };
        let both = || Expected {
            microdollars: 820_000,
            tokens: 324_000,
        };
        let a = &turn_1.scopes;
        let b = &turn_2.scopes;
        let campaign = a.campaign_id.clone().expect("campaign");
        let key = |kind: SpendScopeKind, id: &str, window: SpendWindowKind, window_id: &str| {
            SpendRollupKey {
                scope_kind: kind,
                scope_id: id.to_string(),
                window_kind: window,
                window_id: window_id.to_string(),
                window_start_ms: match window {
                    SpendWindowKind::Daily => DAY_START_MS,
                    SpendWindowKind::Weekly => WEEK_START_MS,
                    SpendWindowKind::Monthly => MONTH_START_MS,
                    SpendWindowKind::PerBranch | SpendWindowKind::PerCampaign => 0,
                },
            }
        };
        let mut rows = Vec::new();
        // Each branch holds only its own turn, on every window.
        for (branch, totals) in [
            (&a.session_id, one as fn() -> Expected),
            (&b.session_id, two),
        ] {
            for window in [
                SpendWindowKind::Daily,
                SpendWindowKind::Weekly,
                SpendWindowKind::Monthly,
            ] {
                rows.push((key(SpendScopeKind::Branch, branch, window, ""), totals()));
            }
            rows.push((
                key(
                    SpendScopeKind::Branch,
                    branch,
                    SpendWindowKind::PerBranch,
                    branch,
                ),
                totals(),
            ));
            rows.push((
                key(
                    SpendScopeKind::Branch,
                    branch,
                    SpendWindowKind::PerCampaign,
                    &campaign,
                ),
                totals(),
            ));
        }
        // The shared scopes hold both turns on their calendar and campaign
        // windows, and each turn on its own branch's window.
        for (kind, id) in [
            (SpendScopeKind::Campaign, campaign.as_str()),
            (SpendScopeKind::Role, a.role.as_str()),
            (
                SpendScopeKind::Department,
                a.team_id.as_deref().expect("team"),
            ),
            (SpendScopeKind::Org, a.org_id.as_str()),
        ] {
            for window in [
                SpendWindowKind::Daily,
                SpendWindowKind::Weekly,
                SpendWindowKind::Monthly,
            ] {
                rows.push((key(kind, id, window, ""), both()));
            }
            rows.push((
                key(kind, id, SpendWindowKind::PerCampaign, &campaign),
                both(),
            ));
            rows.push((
                key(kind, id, SpendWindowKind::PerBranch, &a.session_id),
                one(),
            ));
            rows.push((
                key(kind, id, SpendWindowKind::PerBranch, &b.session_id),
                two(),
            ));
        }
        rows
    }

    /// Assert the exact totals of every expected row, and that the
    /// organization holds no other row.
    async fn assert_rollups(db: &Database, turn_1: &SpendTurn, turn_2: &SpendTurn, stage: &str) {
        let store = SpendLedgerStore::new(db.pool());
        let org = &turn_1.scopes.org_id;
        let expected = expected_rows(turn_1, turn_2);
        for (key, totals) in &expected {
            let row = store
                .rollup(org, key)
                .await
                .expect("read rollup")
                .unwrap_or_else(|| panic!("{stage}: no rollup row at {key:?}"));
            assert_eq!(
                (
                    row.spent_microdollars,
                    row.spent_tokens,
                    row.unpriced_requests
                ),
                (totals.microdollars, totals.tokens, 0),
                "{stage}: totals at {key:?}"
            );
        }
        // Every scope kind is covered, each with all five windows.
        for kind in SpendScopeKind::ALL {
            for window in SpendWindowKind::ALL {
                assert!(
                    expected
                        .iter()
                        .any(|(key, _)| key.scope_kind == *kind && key.window_kind == *window),
                    "{stage}: the expectation misses {kind}/{window}"
                );
            }
        }
        let count_sql = crate::dialect::portable(
            db.pool(),
            "SELECT COUNT(*) FROM spend_window_rollups WHERE org_id = ?",
        )
        .await
        .expect("portable");
        let count: i64 = sqlx::query_scalar(&count_sql)
            .bind(org.as_str())
            .fetch_one(db.pool())
            .await
            .expect("count rollups");
        assert_eq!(
            usize::try_from(count).expect("count"),
            expected.len(),
            "{stage}: rollup rows"
        );

        // The pre-turn read of a turn's hierarchy returns exactly its keys.
        let read = store.turn_rollups(&turn_2.scopes, TURN_2_AT_MS).await.expect("turn rollups");
        assert_eq!(
            read.iter().map(|row| row.key.clone()).collect::<Vec<_>>(),
            turn_2.scopes.rollup_keys(TURN_2_AT_MS),
            "{stage}: turn_rollups"
        );
    }

    async fn exercise(db: &Database, backend: &str) {
        let run = uuid::Uuid::new_v4().simple().to_string();
        let org = format!("org-{run}");
        let (turn_1, turn_2) = turns(&org, &run);
        let store = SpendLedgerStore::new(db.pool());

        assert!(
            matches!(
                store.record_turn(&turn_1).await.expect("record turn 1"),
                SpendRecordOutcome::Recorded { .. }
            ),
            "{backend}: turn 1 is new"
        );
        assert!(
            matches!(
                store.record_turn(&turn_2).await.expect("record turn 2"),
                SpendRecordOutcome::Recorded { .. }
            ),
            "{backend}: turn 2 is new"
        );
        assert_rollups(db, &turn_1, &turn_2, &format!("{backend} after two turns")).await;

        let entries_1 = store
            .session_entries(&org, &turn_1.scopes.session_id)
            .await
            .expect("entries of session a");
        assert_eq!(entries_1.len(), 1, "{backend}");
        assert_eq!(entries_1[0].turn, turn_1, "{backend}: entry round-trips");

        // Negative control: replaying turn 1, even with other values, is a
        // no-op: no entry, no token and no microdollar is added anywhere.
        let mut replay = turn_1.clone();
        replay.cost_microdollars = Some(9_999_999);
        replay.usage.output += 1_000_000;
        replay.recorded_at_ms += 1;
        assert_eq!(
            store.record_turn(&replay).await.expect("replay turn 1"),
            SpendRecordOutcome::AlreadyRecorded,
            "{backend}: a replay is recognised"
        );
        assert_eq!(
            store.record_turn(&turn_2).await.expect("replay turn 2"),
            SpendRecordOutcome::AlreadyRecorded,
            "{backend}: a verbatim replay is recognised"
        );
        assert_rollups(db, &turn_1, &turn_2, &format!("{backend} after replays")).await;
        let entries_1 = store
            .session_entries(&org, &turn_1.scopes.session_id)
            .await
            .expect("entries of session a");
        assert_eq!(entries_1.len(), 1, "{backend}: the replay added no entry");
        assert_eq!(
            entries_1[0].turn, turn_1,
            "{backend}: the stored turn is the first"
        );
    }

    /// Recording two turns populates `spend_ledger_entries` and the daily,
    /// weekly, monthly, per_campaign and per_branch rollups of the branch,
    /// campaign, role, department and org scopes with exact sums, on SQLite
    /// and on PostgreSQL; a replayed `(session_id, request_id)` changes
    /// nothing.
    ///
    /// @tag spend-circuit-breakers
    /// @spec specs/Spend-Circuit-Breakers.md#database-tables-crateslocal-db
    #[tokio::test]
    async fn test_spend_ledger_migrations_and_atomic_window_rollups() {
        assert_eq!(
            SpendWindowKind::Daily.window_start_ms(TURN_1_AT_MS),
            DAY_START_MS
        );
        assert_eq!(
            SpendWindowKind::Weekly.window_start_ms(TURN_1_AT_MS),
            WEEK_START_MS
        );
        assert_eq!(
            SpendWindowKind::Monthly.window_start_ms(TURN_2_AT_MS),
            MONTH_START_MS
        );

        let dir = tempfile::tempdir().expect("tempdir");
        let sqlite =
            Database::open_sqlite_path(&dir.path().join("spend.db"), &PoolConfig::default())
                .await
                .expect("open and migrate SQLite");
        exercise(&sqlite, "sqlite").await;

        let url = std::env::var("DATABASE_URL")
            .expect("just test-rust-package must provide an ephemeral PostgreSQL DATABASE_URL");
        assert!(
            url.starts_with("postgres://") || url.starts_with("postgresql://"),
            "package test DATABASE_URL must target PostgreSQL"
        );
        let postgres = Database::open_postgres(&url, &crate::connection::PostgresConfig::default())
            .await
            .unwrap_or_else(|error| panic!("open and migrate PostgreSQL: {error}"));
        assert_eq!(postgres.backend(), DatabaseBackend::Postgres);
        exercise(&postgres, "postgres").await;
    }
}

#[cfg(test)]
mod workspace_breaker_tests {
    use super::*;
    use ah_domain_types::spend::SpendWindowKind;

    /// 2026-11-01T00:00:00Z and 2026-12-01T00:00:00Z: two monthly epochs.
    const NOVEMBER_MS: i64 = 1_793_491_200_000;
    const DECEMBER_MS: i64 = 1_796_083_200_000;

    fn reading(
        workspace: &str,
        start_ms: i64,
        state: WorkspaceBreakerState,
        spent: u64,
        at_ms: i64,
    ) -> WorkspaceBreakerReading {
        WorkspaceBreakerReading {
            org_id: "org-breakers".to_string(),
            workspace_uid: workspace.to_string(),
            window_kind: SpendWindowKind::Monthly,
            window_start_ms: start_ms,
            state,
            ceiling_microdollars: (state != WorkspaceBreakerState::Unlimited).then_some(10_000_000),
            spent_microdollars: spent,
            measured_at_ms: at_ms,
        }
    }

    async fn exercise(db: &Database, backend: &str) {
        let store = WorkspaceBreakerStore::new(db.pool());
        // Unique per run: the PostgreSQL database may outlive one test run.
        let run = uuid::Uuid::new_v4();
        let ws = format!("ws-{backend}-{run}");
        let armed = WorkspaceBreakerState::Armed;
        let tripped = WorkspaceBreakerState::Tripped;

        // The epoch's first measurement is a transition; the same state again
        // is not, and writes nothing (the first reading's figures stay).
        assert!(store.record(&reading(&ws, NOVEMBER_MS, armed, 1, 100)).await.unwrap());
        assert!(!store.record(&reading(&ws, NOVEMBER_MS, armed, 5, 200)).await.unwrap());
        let row = store
            .get("org-breakers", &ws, SpendWindowKind::Monthly, NOVEMBER_MS)
            .await
            .unwrap()
            .expect("recorded");
        assert_eq!(row.reading.state, armed, "{backend}");
        assert_eq!(row.reading.spent_microdollars, 1, "{backend}");
        assert_eq!(row.reading.measured_at_ms, 100, "{backend}");

        // The trip is recorded once, however many measurements observe it.
        assert!(
            store
                .record(&reading(&ws, NOVEMBER_MS, tripped, 10_000_000, 300))
                .await
                .unwrap()
        );
        for at in [400, 500, 600] {
            assert!(
                !store.record(&reading(&ws, NOVEMBER_MS, tripped, 11_000_000, at)).await.unwrap(),
                "{backend}: a trip already recorded is not recorded again"
            );
        }
        let row = store
            .get("org-breakers", &ws, SpendWindowKind::Monthly, NOVEMBER_MS)
            .await
            .unwrap()
            .expect("recorded");
        assert_eq!(row.reading.state, tripped, "{backend}");
        assert_eq!(row.reading.spent_microdollars, 10_000_000, "{backend}");
        assert_eq!(row.reading.measured_at_ms, 300, "{backend}");

        // A raised ceiling re-arms the epoch, and a later trip is new.
        assert!(store.record(&reading(&ws, NOVEMBER_MS, armed, 11_000_000, 700)).await.unwrap());
        assert!(
            store
                .record(&reading(&ws, NOVEMBER_MS, tripped, 12_000_000, 800))
                .await
                .unwrap()
        );

        // The next epoch has a row of its own, and its trip is a transition.
        assert!(
            store
                .record(&reading(&ws, DECEMBER_MS, tripped, 20_000_000, 900))
                .await
                .unwrap()
        );
        let rows = store.list("org-breakers", &ws).await.unwrap();
        assert_eq!(rows.len(), 2, "{backend}: one row per epoch");
        assert_eq!(rows[0].reading.window_start_ms, NOVEMBER_MS);
        assert_eq!(rows[1].reading.window_start_ms, DECEMBER_MS);

        // The tripped epochs from a window start on: the December trip, not
        // November's (tripped too, but before the bound), and no armed or
        // unlimited epoch. Filtered to this run's workspace, because the
        // PostgreSQL database may hold other runs' rows.
        let tripped_since = |bound: i64| {
            let ws = ws.clone();
            async move {
                store
                    .list_tripped_since(bound)
                    .await
                    .unwrap()
                    .into_iter()
                    .filter(|row| row.reading.workspace_uid == ws)
                    .map(|row| row.reading.window_start_ms)
                    .collect::<Vec<_>>()
            }
        };
        assert_eq!(tripped_since(DECEMBER_MS).await, [DECEMBER_MS], "{backend}");
        assert_eq!(
            tripped_since(NOVEMBER_MS).await,
            [NOVEMBER_MS, DECEMBER_MS],
            "{backend}: both epochs are tripped"
        );
        assert!(
            store.record(&reading(&ws, DECEMBER_MS, armed, 20_000_000, 950)).await.unwrap(),
            "{backend}: a raised ceiling re-arms December"
        );
        assert_eq!(
            tripped_since(NOVEMBER_MS).await,
            [NOVEMBER_MS],
            "{backend}: an armed epoch is not listed"
        );

        // An unlimited window records no ceiling.
        let other = format!("ws-{backend}-{run}-unlimited");
        let unlimited = WorkspaceBreakerState::Unlimited;
        assert!(store.record(&reading(&other, NOVEMBER_MS, unlimited, 99, 10)).await.unwrap());
        let row = store
            .get(
                "org-breakers",
                &other,
                SpendWindowKind::Monthly,
                NOVEMBER_MS,
            )
            .await
            .unwrap()
            .expect("recorded");
        assert_eq!(row.reading.state, unlimited);
        assert_eq!(row.reading.ceiling_microdollars, None);

        // Fail-closed inputs: no lifecycle windows, no empty identities.
        let mut lifecycle = reading(&ws, 0, armed, 0, 1);
        lifecycle.window_kind = SpendWindowKind::PerCampaign;
        assert!(store.record(&lifecycle).await.is_err());
        assert!(store.record(&reading("", NOVEMBER_MS, armed, 0, 1)).await.is_err());
    }

    /// A workspace breaker's window epoch records each transition once: the
    /// first measurement, a trip, a re-arm by a raised ceiling and a re-trip,
    /// never a repeated state; a new epoch gets its own row. On SQLite and
    /// on PostgreSQL.
    ///
    /// @tag spend-circuit-breakers
    /// @spec specs/Spend-Circuit-Breakers.md#workspace-template-circuit-breaker
    #[tokio::test]
    async fn workspace_breaker_states_record_each_transition_once_per_epoch() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sqlite =
            Database::open_sqlite_path(&dir.path().join("breakers.db"), &PoolConfig::default())
                .await
                .expect("open and migrate SQLite");
        exercise(&sqlite, "sqlite").await;

        let url = std::env::var("DATABASE_URL")
            .expect("just test-rust-package must provide an ephemeral PostgreSQL DATABASE_URL");
        assert!(
            url.starts_with("postgres://") || url.starts_with("postgresql://"),
            "package test DATABASE_URL must target PostgreSQL"
        );
        let postgres = Database::open_postgres(&url, &crate::connection::PostgresConfig::default())
            .await
            .unwrap_or_else(|error| panic!("open and migrate PostgreSQL: {error}"));
        exercise(&postgres, "postgres").await;
    }
}
