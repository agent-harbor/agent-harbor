// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Reusable hosted migration and credential-file preflight library.
//!
//! The production executable is intentionally thin. All sequencing and
//! validation lives here so tests and deployment preflights exercise the same
//! contract as `ah-migrate` itself.

use std::collections::BTreeSet;
use std::path::Path;
use std::str::FromStr;
use std::sync::Arc;

use ah_hosted_catalog::{
    HostedMigrationRequest, HostedPlatformMigrator, OrgContextKey, PgNames, decode_kek, quote_ident,
};
use serde::Serialize;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{ConnectOptions, Connection, PgPool};

/// The only privileged database variable accepted by the migration process.
pub const MIGRATION_DATABASE_URL_ENV: &str = "AH_MIGRATION_DATABASE_URL";
/// Organization-context signing key required by both migration and serving.
pub const ORG_CONTEXT_HMAC_KEY_ENV: &str = "AH_ORG_CONTEXT_HMAC_KEY";
/// PostgreSQL application identity for the product half of the one-shot.
pub const PRODUCT_MIGRATION_APPLICATION_NAME: &str = "ah-migrate-product";
/// PostgreSQL application identity for the platform half of the one-shot.
pub const PLATFORM_MIGRATION_APPLICATION_NAME: &str = "ah-migrate-platform";
/// PostgreSQL application identity for product tables added after the pinned
/// platform submodule's optional-table registry.
pub const PRODUCT_POLICY_APPLICATION_NAME: &str = "ah-migrate-product-policy";

/// Record the CAUSE of an opaque platform-migration failure in the log, and
/// return the deliberately cause-free [`MigrationError::PlatformMigration`].
///
/// Why the split: `MigrationError` is rendered to operators and to CLI output,
/// and the inputs it could otherwise quote — the migration database URL and its
/// password — are credentials, so the RETURNED error stays redacted. The log is
/// the recoverable channel, per
/// [specs/Logging-Guidelines.md](../../specs/Logging-Guidelines.md)
/// ("Never log sensitive information: API keys, passwords, tokens").
///
/// What is safe to log here: every pool this crate builds calls
/// [`ConnectOptions::disable_statement_logging`], so a `sqlx` error's `Display`
/// cannot contain the failing statement or its bound parameters — only the
/// PostgreSQL server's own diagnostic (for example `column
/// "agentharborfs_branch_id" does not exist`), which is what makes a real
/// migration failure diagnosable. See
/// <https://docs.rs/sqlx/latest/sqlx/trait.ConnectOptions.html#method.disable_statement_logging>.
/// Sites whose error value can embed the connection URL itself (URL parsing and
/// pool construction) deliberately do NOT use this helper; they keep their own
/// distinct, already-unambiguous `MigrationError` variants.
///
/// `phase` names WHICH step failed. Three distinct phases previously shared the
/// single `PlatformMigration` label, so a failure in any of them was
/// indistinguishable from the others.
fn platform_migration_failure(
    phase: &'static str,
    error: impl std::fmt::Display,
) -> MigrationError {
    tracing::warn!(
        component = "ah-migrate",
        operation = "hosted_platform_migration",
        phase,
        error = %error,
        "hosted platform migration phase failed; the returned error stays \
         redacted as MigrationError::PlatformMigration"
    );
    MigrationError::PlatformMigration
}

/// Same as [`platform_migration_failure`] for failures that have no underlying
/// error value: a structural precondition the migrator itself rejected. `detail`
/// is a compile-time constant, so it can never carry runtime data.
fn platform_migration_violation(phase: &'static str, detail: &'static str) -> MigrationError {
    tracing::warn!(
        component = "ah-migrate",
        operation = "hosted_platform_migration",
        phase,
        violation = detail,
        "hosted platform migration precondition violated; the returned error \
         stays redacted as MigrationError::PlatformMigration"
    );
    MigrationError::PlatformMigration
}

/// Product migration phase selected by the operator.
///
/// There is deliberately no `Default` implementation: the phase is an explicit
/// operator statement on the command line and in the NixOS module.
///
/// `full-current` is the only phase. The former `legacy-signed-context` and
/// `schema-only-expansion` phases existed to upgrade databases migrated by the
/// retired pre-genesis migration chain in place across a mixed-version
/// rollout; such databases are now dropped and recreated from the genesis
/// migration by `full-current` itself (see `docs/Database-Migrations.md`), so
/// those spellings are rejected as unknown.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MigrationPhase {
    /// Recreate a legacy database if there is one, apply the complete current
    /// product migration set, then run the platform's authoritative migration.
    FullCurrent,
}

impl MigrationPhase {
    /// Stable CLI/systemd spelling for the phase.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::FullCurrent => "full-current",
        }
    }
}

impl FromStr for MigrationPhase {
    type Err = MigrationError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "full-current" => Ok(Self::FullCurrent),
            _ => Err(MigrationError::InvalidPhase),
        }
    }
}

/// Fully resolved one-shot migration configuration.
pub struct MigrationConfig {
    /// Privileged product/platform schema-owner URL. Never logged or accepted
    /// on the command line.
    pub migration_database_url: String,
    /// Exactly 32-byte organization-context secret. Its `Debug` implementation
    /// redacts key material; the bytes cross only the hosted-migration seam.
    ///
    /// This is a KEY and not a signer: the commercial side derives the HMAC
    /// signer (and binds it to `platform_names`' security schema) itself, which
    /// is what it already did with the signer's bytes. Holding only the key is
    /// what lets the signing path stay commercial.
    pub org_context_key: OrgContextKey,
    /// Explicit migration phase.
    pub phase: MigrationPhase,
    /// Isolated platform names for integration tests. Production uses `None`.
    pub platform_names: Option<PgNames>,
    /// The commercial half of the migration.
    ///
    /// This crate owns the ORDER of operations — product migration, product
    /// role/ACL convergence, hosted migration, re-convergence — and reaches the
    /// hosted schema/RLS/role layer only through
    /// [`HostedPlatformMigrator`], so the published product workspace never
    /// names a commercial type.
    ///
    /// Carried in the config rather than passed as a second `run_migration`
    /// argument because `run_migration` has 80 call sites and `MigrationConfig`
    /// 56 construction sites; the field form is the smaller change and leaves
    /// every `run_migration(config)` call unchanged. It is deliberately NOT an
    /// `Option`: a migration that skipped the hosted half would leave an
    /// unmigrated commercial catalog behind a product boot assertion that
    /// expects it, which is the failure the assertion exists to catch.
    pub hosted_migrator: Arc<dyn HostedPlatformMigrator>,
}

impl MigrationConfig {
    /// Resolve the canonical migration URL from a caller-provided environment
    /// lookup without reading process globals in the reusable library.
    ///
    /// `hosted_migrator` is a parameter rather than an environment lookup
    /// because it is not configuration: it is the commercial implementation,
    /// and only a process that links it can supply one.
    pub fn from_lookup(
        phase: MigrationPhase,
        hosted_migrator: Arc<dyn HostedPlatformMigrator>,
        mut lookup: impl FnMut(&str) -> Option<String>,
    ) -> Result<Self, MigrationError> {
        let migration_database_url = lookup(MIGRATION_DATABASE_URL_ENV)
            .filter(|value| !value.is_empty())
            .ok_or(MigrationError::MissingMigrationCredential)?;
        if !is_postgres_url(&migration_database_url) {
            return Err(MigrationError::InvalidMigrationCredential);
        }
        let raw_org_context_key = lookup(ORG_CONTEXT_HMAC_KEY_ENV)
            .filter(|value| !value.is_empty())
            .ok_or(MigrationError::MissingOrgContextKey)?;
        let decoded =
            decode_kek(&raw_org_context_key).ok_or(MigrationError::InvalidOrgContextKey)?;
        let org_context_key =
            OrgContextKey::new(&decoded).map_err(|_| MigrationError::InvalidOrgContextKey)?;
        Ok(Self {
            migration_database_url,
            org_context_key,
            phase,
            platform_names: None,
            hosted_migrator,
        })
    }
}

/// Sanitized, typed one-shot migration failures.
///
/// No variant stores a URL or an underlying driver error: process-level error
/// reporting therefore cannot accidentally print a credential-bearing DSN.
#[derive(Debug, thiserror::Error, Eq, PartialEq)]
pub enum MigrationError {
    /// The migration-only environment did not contain its canonical key.
    #[error("{MIGRATION_DATABASE_URL_ENV} is required in the one-shot migration process")]
    MissingMigrationCredential,
    /// The privileged URL did not select PostgreSQL.
    #[error("{MIGRATION_DATABASE_URL_ENV} must be a PostgreSQL URL")]
    InvalidMigrationCredential,
    /// The one-shot environment did not contain the signer shared with serving.
    #[error("{ORG_CONTEXT_HMAC_KEY_ENV} is required in the one-shot migration process")]
    MissingOrgContextKey,
    /// The signer secret was not an exactly 32-byte supported encoding.
    #[error("{ORG_CONTEXT_HMAC_KEY_ENV} must decode to exactly 32 bytes")]
    InvalidOrgContextKey,
    /// CLI phase spelling was unknown.
    #[error(
        "migration phase must be explicitly set to full-current (the retired legacy-signed-context \
         and schema-only-expansion phases are no longer accepted: legacy databases are recreated \
         from the genesis migration by full-current)"
    )]
    InvalidPhase,
    /// The product migration pool could not connect.
    #[error(
        "product migration database connection failed (details withheld to protect credentials)"
    )]
    ProductConnection,
    /// Product migration/preparation failed.
    #[error("product {phase} migration failed (details withheld to protect credentials)")]
    ProductMigration { phase: &'static str },
    /// Product migration completed or failed, but its privileged pool could not
    /// be proven closed.
    #[error("product privileged database pool cleanup failed")]
    ProductCleanup,
    /// Both the primary product operation and mandatory cleanup failed.
    #[error("product {phase} migration and privileged pool cleanup both failed")]
    ProductMigrationAndCleanup { phase: &'static str },
    /// The platform authoritative schema/RLS migration or its mandatory pool
    /// cleanup failed.
    #[error("platform hosted database migration failed (details withheld to protect credentials)")]
    PlatformMigration,
}

/// Run the product migration/preparation first, close its privileged pool, then
/// run the platform authoritative hosted migration.
///
/// This order is intentional: a fresh database needs the product isolation root
/// before the commercial schema is layered on top. Both operations are
/// idempotent and advisory-lock serialized, so a platform failure can safely be
/// retried without repeating an unsafe contract decision.
pub async fn run_migration(config: MigrationConfig) -> Result<(), MigrationError> {
    // Destructured rather than field-accessed because `platform_names` is MOVED
    // into the hosted request below while `names` (its clone) is still needed
    // after it; borrowing `hosted_migrator` out of `config` and moving another
    // field out of the same value in one expression does not type-check.
    let MigrationConfig {
        migration_database_url,
        org_context_key,
        phase,
        platform_names,
        hosted_migrator,
    } = config;

    run_product_migration(&migration_database_url, phase).await?;

    let names = platform_names.clone().unwrap_or_else(PgNames::production);
    // On an established installation, repair product-owned role/ACL drift
    // before the platform migration performs its exact effective-authority
    // audit. Otherwise an unexpected grant on a product relation can prevent
    // the authoritative product convergence pass from ever running. A fresh
    // installation has no platform roles or signed-context function yet, so
    // this first pass deliberately becomes a no-op there.
    converge_session_delivery_policy(&migration_database_url, &names, false).await?;

    let platform_migration_url = migration_url_with_application_name(&migration_database_url)?;

    hosted_migrator
        .migrate_hosted_database(HostedMigrationRequest {
            migration_url: platform_migration_url,
            org_context_key,
            names: platform_names,
        })
        .await
        .map_err(|error| platform_migration_failure("platform_catalog", error))?;

    // Re-run convergence after the platform pass so fresh installations receive
    // the forced-RLS layer and established installations bind it to the current
    // signed-context implementation.
    converge_session_delivery_policy(&migration_database_url, &names, true).await
}

/// Session-supervision ledger relations (Agent Session Supervision §§3, 11).
///
/// They postdate the pinned platform tenant registry, so product convergence
/// owns their forced-RLS posture. Every access goes through
/// `SessionObligationStore` inside a signed tenant transaction; there is no
/// tenant-global consumer, so neither the platform worker nor the delivery
/// worker receives any authority on them. Request traffic creates and
/// advances ledger rows but has no runtime reason to delete supervision
/// evidence.
///
/// The list is shared with the real-hosted `ah-rest-server` boot posture check
/// (`crates/ah-rest-server/src/dependencies.rs`), which refuses startup when
/// any of these relations drifts from the posture converged here.
const SESSION_SUPERVISION_LEDGER_TABLES: [&str; 5] =
    ah_local_db::HOSTED_SESSION_SUPERVISION_LEDGER_TABLES;

/// Request-role privileges on every [`SESSION_SUPERVISION_LEDGER_TABLES`]
/// relation: request traffic creates (INSERT), reads (SELECT) and advances
/// (UPDATE) ledger rows, and never deletes supervision evidence. The grant is
/// list-wide, so the append-only `session_recovery_evidence` holds UPDATE as
/// well; only its store keeps it append-only
/// (issues/2026-12-07-the-hosted-request-role-can-update-the-append-only-recovery-evidence-ledger.org).
const SESSION_SUPERVISION_LEDGER_REQUEST_PRIVILEGES: &str = "SELECT, INSERT, UPDATE";

/// Request-role privileges on `session_delivery_operations`, the
/// durable-delivery journal: request traffic creates operations and reads and
/// advances them in the owning org's signed tenant transaction, and has no
/// runtime reason to delete journal evidence.
const SESSION_DELIVERY_OPERATIONS_REQUEST_PRIVILEGES: &str = "SELECT, INSERT, UPDATE";

/// Privileges of the product background login (`ah_session_delivery_worker`)
/// on `session_delivery_operations`, through its constant-`true`
/// `ah_worker_cross_org` policy: it claims and advances existing operations
/// across organizations, and must not be able to invent or delete one.
const SESSION_DELIVERY_OPERATIONS_DELIVERY_PRIVILEGES: &str = "SELECT, UPDATE";

/// The durable-delivery journal's two source relations. Product convergence
/// owns their complete forced-RLS posture: request traffic stays
/// tenant-scoped ([`SESSION_DELIVERY_SOURCE_REQUEST_PRIVILEGES`]), maintenance
/// stays read-only and gated, and the background login receives only the
/// post-acknowledgement finalization it needs
/// ([`SESSION_DELIVERY_SOURCE_DELIVERY_PRIVILEGES`]).
const SESSION_DELIVERY_SOURCE_TABLES: [&str; 2] = ["session_suggestions", "feedback_requests"];

/// Request-role privileges on each [`SESSION_DELIVERY_SOURCE_TABLES`] relation.
const SESSION_DELIVERY_SOURCE_REQUEST_PRIVILEGES: &str = "SELECT, INSERT, UPDATE, DELETE";

/// Background-login privileges on each [`SESSION_DELIVERY_SOURCE_TABLES`]
/// relation, through its constant-`true` `ah_session_delivery_worker` policy:
/// a crash after acknowledgement may leave source completion to the periodic
/// worker, which reads and completes the source row.
const SESSION_DELIVERY_SOURCE_DELIVERY_PRIVILEGES: &str = "SELECT, UPDATE";

/// Request-role privileges on `audit_events`. It predates the platform's
/// optional-table registry, so product convergence owns its complete
/// forced-RLS posture: signed tenant requests read and write it, and the
/// request role keeps USAGE and SELECT on its id sequence.
const AUDIT_EVENTS_REQUEST_PRIVILEGES: &str = "SELECT, INSERT, UPDATE, DELETE";

/// Background-login privileges on `audit_events`: the suggestion approval
/// audit is part of an acknowledged operation's atomic finalization, so the
/// login may only append, through its one INSERT-only
/// `ah_session_delivery_worker` policy, with USAGE on the id sequence.
const AUDIT_EVENTS_DELIVERY_PRIVILEGES: &str = "INSERT";

/// Product genesis tenant relations absent from the pinned platform registry
/// whose every hosted accessor already runs in the signed tenant transaction,
/// with the exact request-role privileges each one needs.
///
/// * `cloud_image_intents`: the local daemon's durable cloud image intents.
///   Only the daemon's SQLite `SqliteCloudImageIntentStore` writes them; the
///   hosted starting-point image-GC status reads the org's intents through
///   `CloudImageIntentStatusStore`, so the request role may only read them.
/// * `drafts`: `DraftStore::for_database` (REST drafts handlers) inserts,
///   reads, updates (`SELECT ... FOR UPDATE` included) and deletes drafts.
/// * `events`: the legacy per-session event log. Its only hosted accessor is
///   the admin usage count inside `begin_tenant_operation`; nothing writes it,
///   so the request role may only read it.
/// * `fs_snapshots`: the REST session timeline's snapshot metadata, and a
///   hosted deployment's registry of the snapshots its executors hold.
///   `FsSnapshotStore` inserts a row when a snapshot, moment or checkpoint is
///   created, lists a session's rows for the timeline and the organization's
///   executor-held rows for `GET /api/v1/snapshots`, and deletes an
///   executor-held snapshot's rows once its executor deleted it
///   (`DELETE /api/v1/snapshots/{id}`, the reclaim route;
///   Hosted-Tenant-Isolation.md §"The server's own filesystem"). Nothing
///   updates one, so the request role gets SELECT, INSERT and DELETE. Its
///   inserts draw the id from the owned `fs_snapshots_id_seq`.
/// * `image_gc_reconciliation_runs`: the daemon's startup image-GC
///   reconciliation outcomes. Only the daemon's SQLite
///   `ImageGcReconciliationStore` writes them; the hosted image-GC status
///   reads the org's latest run, so the request role may only read them.
/// * `login_requests`: `LoginRequestStore` (REST login-request handlers)
///   creates, reads, lists and transitions login requests, each operation in
///   the owning org's signed tenant transaction. A transition or expiry is an
///   UPDATE of `status`/`completed_at`, and nothing deletes a login request,
///   so the request role gets no DELETE. The executor gateway's compute-order
///   definers read it and update its `approval` column as the schema owner
///   ([`converge_executor_gateway_control_plane`]); no worker or gateway login
///   holds anything on it.
/// * `org_executor_policies`: the per-org executor policy
///   (Executor-Enrollment.md §2.4.5, §3.4.1). `OrgExecutorPolicyStore` reads
///   it in the owning org's signed tenant transaction; the read must be
///   signed, because an absent row is the permissive default policy.
///   Nothing in hosted serving writes it yet (the revocation and
///   `access_epoch` writers are not wired), so the request role may only read
///   it: a tenant request can neither lift its own org's revocation nor lower
///   its epoch.
/// * `policy_decision_log`: the per-org tamper-evident decision chain
///   (Executor-Enrollment.md §3.4.1). `PolicyDecisionLogStore` appends and
///   counts in the owning org's signed tenant transaction. The spec requires
///   INSERT-only grants beside the append-only trigger, so the request role
///   gets SELECT (the chain head and the rate-limit count) and INSERT, and
///   never UPDATE or DELETE.
///
/// * `execution_profile_revisions`, `execution_profile_bindings`,
///   `execution_profile_binding_revisions`: published execution profile
///   revisions and the bindings that pin them (Execution-Profiles.md
///   "Configuration and revisions"). `ExecutionProfileRevisions` publishes
///   (insert-if-absent), reads, creates a binding with its first revision and
///   appends a binding revision, each in the owning org's signed tenant
///   transaction. Revisions and binding revisions are immutable history (an
///   UPDATE/DELETE trigger refuses any writer) and nothing deletes a binding,
///   so the request role gets SELECT and INSERT only. Their text keys have no
///   sequence.
/// * `execution_contracts`: the execution contracts admission persisted
///   before dispatch (Execution-Profiles.md "Admission"). `ExecutionContracts`
///   inserts (insert-if-absent, keyed by contract, idempotency key, task and
///   session) and reads in the owning org's signed tenant transaction, from
///   task creation, sub-session creation and the executor's launch. Rows are
///   immutable (an UPDATE/DELETE trigger refuses any writer), so the request
///   role gets SELECT and INSERT only. Its text key has no sequence.
/// * `binding_budgets`: binding spend ceilings (Execution-Profiles.md
///   "Binding budgets"). `BindingBudgets` reads, sets (upsert), tops up and
///   removes a ceiling in the owning org's signed tenant transaction, from
///   admission and the binding-budget routes, so the request role gets
///   SELECT, INSERT, UPDATE and DELETE. Its text key has no sequence.
/// * `conversation_dispatches`: inbound conversation messages dispatched
///   onto tasks (External-Conversation-Routing.md "Conversation dispatch").
///   `ConversationDispatches` records a dispatch, advances its state (task,
///   reply, draft decision, delivery receipt) and reads it, each in the
///   owning org's signed tenant transaction; nothing deletes one, so the
///   request role gets SELECT, INSERT and UPDATE. Its text key has no
///   sequence.
/// * `inbound_login_mailbox_owners`: the owners of the inbound email
///   bridge's login mailboxes (Email-Login-Link-Forwarding.md "Production
///   Login-Mailbox Entry Point"). `InboundLoginMailboxOwners` sets a mailbox
///   up, reads and lists the caller's mailboxes, rotates (an UPDATE), records
///   the open pending login's sender profile (an UPDATE) and revokes (a
///   DELETE), each in the owning org's signed tenant transaction from the
///   `/api/v1/login-mailboxes` routes, so the request role gets SELECT,
///   INSERT, UPDATE and DELETE. Its text key has no sequence. The two
///   tenant-less login tables it keys (`inbound_login_addresses`,
///   `inbound_login_requests`) carry no `org_id` and are not tenant relations.
/// * `imported_sessions`: the imported sessions' provenance and native-file
///   check values (Fleet-Session-Archive.md §3; migration
///   `20261024000500_imported_sessions`). `ImportedSessions` registers a
///   session (INSERT), reads it by key or session id (SELECT), stores its
///   new native-file values and raises its recording generation (UPDATE),
///   and the recording routes read it to admit an executor's
///   `session_import` token and check its generation, each in the owning
///   org's signed tenant transaction. Nothing deletes a row but the cascade
///   of its session's deletion, so the request role gets no DELETE. Its text
///   key has no sequence.
/// * `session_prompt_snapshots`: each session's assembled prompt
///   (Enabled-Practices.md "Prompt assembly"; migration
///   `20261027000100_session_prompt_snapshots`). `PromptSnapshotStore`
///   records a snapshot once (`INSERT … ON CONFLICT DO NOTHING`) and reads a
///   session's, a fork's parent's or a sub-session's parent's back, each in
///   the owning org's signed tenant transaction: on a hosted server the
///   dispatch of a session placed on an organization's executor, which runs
///   on the request login like the operation progress driver's writes. A
///   snapshot is never rewritten and goes only with its organization, so the
///   request role gets SELECT and INSERT only. Its text key has no sequence.
/// * `voice_call_records`: the hub's call records (Voice-Channel.md
///   "Records"; migration `20261209180000_voice_call_records`). `CallRecordStore`
///   writes a call request's or urgent call's record whole on each change
///   (`INSERT … ON CONFLICT DO UPDATE`, keeping the newer write) and the call
///   history reads it, each in the owning org's signed tenant transaction.
///   Only request traffic records or reads a call, and a record goes only
///   with its organization, so the request role gets SELECT, INSERT and
///   UPDATE and no worker holds any authority. Its text key has no sequence.
/// * `manager_session_installers`: the installer of each Manager session
///   (Manager-Agent.md FM-AREQ52, FM23 step 5; migration
///   `20261206001000_manager_session_installers`).
///   `ManagerSessionInstallers` records a session's installer once when the
///   Manager session is launched (`INSERT … ON CONFLICT DO NOTHING`) and
///   reads it back whenever the server mints the session's credential (a
///   placement dispatch, one recovered after a restart, a resume), each in
///   the owning org's signed tenant transaction on the request login. A row
///   is never rewritten and goes only with its organization, so the request
///   role gets SELECT and INSERT only. Its text key has no sequence.
/// * `chat_sessions`, `chat_blind_index`: the sealed FSA5 session index of
///   migration `20261028000100_chat_history_session_index`
///   (Fleet-Session-Archive.md §4). This build no longer reads or writes
///   them: the index lives on `conversations` (below). They stay, and stay
///   converged as before, because an earlier release on the same database
///   still writes entries (INSERT, UPDATE), reads them (SELECT) and deletes
///   a re-imported session's entry and tokens (DELETE), each in the owning
///   org's signed tenant transaction (docs/Database-Migrations.md rule 8;
///   dropping them needs a flatten). The tokens are inserted and deleted,
///   never updated. Neither text key has a sequence.
/// * `chat_org_installs`: the chat-platform installs
///   (External-Conversation-Routing.md "`chat_org_installs`"; migration
///   `20261116000100_chat_org_installs_hosted_store`). The request-scoped
///   `ChatOrgInstallStore` creates an install from an install callback
///   (INSERT), reads an organization's installs (the install routes, the
///   chat-install placement info) and stores new metadata or a revocation
///   (UPDATE), each in the install's organization's signed tenant
///   transaction. Nothing deletes an install (revocation sets `revoked_at`),
///   so the request role gets no DELETE; its inserts draw the id from the
///   owned `chat_org_installs_id_seq` through the column default, which needs
///   only USAGE. A GitHub or GitLab webhook delivery finds its install
///   through the SECURITY DEFINER resolvers [`converge_chat_install_resolvers`]
///   converges after this table's floor (their owner holds SELECT through one
///   owner-only policy); every other lookup that names no organization (a
///   routing secret alone, a Slack team or enterprise, the poll supervisors'
///   listings) is refused by the request-scoped store and needs no authority.
/// * `person_passkeys`: the passkeys people register to confirm themselves on
///   a hosted deployment (Interactive-Login-Requests.md APR-AREQ6, the hosted
///   passkey; migration `20261117000300_person_passkeys`). The person-passkey
///   routes register one (INSERT), read a person's passkeys (SELECT) and record
///   an accepted assertion's counter or disable a passkey (UPDATE), each in the
///   organization's signed tenant transaction. Nothing deletes a passkey (a
///   disabled one stays on record), so the request role gets no DELETE. Its
///   text key has no sequence.
///
/// * `approval_front_ends`: the front-ends a person enrolled to decide approval
///   requests themselves (Interactive-Login-Requests.md APR-AREQ12; migration
///   `20261205000200_approval_front_ends`). The front-end routes enrol one
///   (INSERT), read an organization's front-ends (SELECT) and record a
///   decision or revoke one (UPDATE), each in the organization's signed tenant
///   transaction. Nothing deletes a front-end (a revoked one stays on record),
///   so the request role gets no DELETE. Its text key has no sequence.
///
/// * `chat_backfill_cursors`, `chat_sync_conversations`, `chat_sync_listings`,
///   `chat_sync_accounts`, `chat_sync_account_throttle`, `chat_accounts`,
///   `chat_session_aliases`: the chat history's sync state
///   ([`ah_local_db::SYNC_STATE_TABLES`]; Encrypted-Chat-History-Database.md
///   "Tenant-scoped history (FSA12)"; migration
///   `20261117000100_chat_history_sync_state_tenancy`). Each row is one
///   member's: the backfill records where the member's provider accounts
///   stand, and a tenant data move reads, writes, rewrites and removes them,
///   so the request role gets SELECT, INSERT, UPDATE and DELETE. Besides the
///   floor, each carries the RESTRICTIVE owner policy
///   [`ah_local_db::HOSTED_HISTORY_OWNER_POLICY`] scoped to the request role
///   (`owner_user_id = current_user_id()`), so a transaction signed for the
///   organization and the member (`Database::begin_tenant_member_tx`)
///   reaches only that member's rows. No text key has a sequence.
/// * `conversations`, `history_sync_cursors`: the history's content store on
///   PostgreSQL ([`ah_local_db::HISTORY_CONTENT_TABLES`];
///   Encrypted-Chat-History-Database.md "The PostgreSQL content store";
///   migration `20261120000100_history_content_store`). The content store
///   (`ah_local_db::history::PgContentStore`) writes, rereads, replaces and
///   deletes a member's conversations and cursors, and the session index
///   writes and deletes a coding session's conversation, so the request role
///   gets SELECT, INSERT, UPDATE and DELETE. `conversations` also holds the
///   coding sessions' FSA5 index (Fleet-Session-Archive.md §4): an entry is
///   the tenant's `session-history` row, written when a recording is
///   appended or finalized, read to search and excerpt, and deleted with a
///   re-imported or deleted session, in the owning org's signed tenant
///   transaction; it replaced the sealed `chat_sessions` and
///   `chat_blind_index` of migration `20261028000100` (above), which stay
///   for earlier releases. Both carry the owner policy
///   too: on `history_sync_cursors` the strict predicate, on `conversations`
///   `owner_user_id = '' OR owner_user_id = current_user_id()`
///   ([`ah_local_db::hosted_history_owner_predicate_of`]), because a coding
///   session's row belongs to the tenant (`''`) and is written in a
///   transaction signed for the organization alone. No text key has a
///   sequence.
/// * `history_index_words`: the vocabulary of a tenant's coding sessions on
///   PostgreSQL (`vocabulary-trigrams`; migration
///   `20261125006000_history_index_features`). The session index adds a
///   coding session's words when it writes its entry and reads them to
///   expand and suggest query words, in the owning org's signed tenant
///   transaction; it never updates a row, and a tenant data move removes
///   them, so the request role gets SELECT, INSERT and DELETE. Its rows are
///   the tenant's (`''`), so it carries the owner policy of
///   `conversations`. No text key has a sequence.
/// * `history_index_segments`: a coding session's index rows on PostgreSQL
///   (migration `20261126001000_history_index_segments`): its text per class
///   and segment in pieces of at most 64 KiB, which the session index
///   replaces whole when it writes the entry and reads to search, in the
///   owning org's signed tenant transaction; it never updates a row, and the
///   rows go with their entry (a foreign key on `conversations`), so the
///   request role gets SELECT, INSERT and DELETE. Its rows are the tenant's
///   (`''`), so it carries the owner policy of `conversations`. No text key
///   has a sequence.
///
/// No worker principal has a consumer, so neither receives authority.
/// Maintenance keeps its gated SELECT. The real-hosted boot posture check in
/// `crates/ah-rest-server/src/dependencies.rs` asserts the same privileges.
const REQUEST_SIGNED_TENANT_TABLES: [(&str, &str); 35] = [
    ("approval_front_ends", "SELECT, INSERT, UPDATE"),
    ("binding_budgets", "SELECT, INSERT, UPDATE, DELETE"),
    ("chat_accounts", "SELECT, INSERT, UPDATE, DELETE"),
    ("chat_backfill_cursors", "SELECT, INSERT, UPDATE, DELETE"),
    ("chat_blind_index", "SELECT, INSERT, DELETE"),
    ("chat_org_installs", "SELECT, INSERT, UPDATE"),
    ("chat_session_aliases", "SELECT, INSERT, UPDATE, DELETE"),
    ("chat_sessions", "SELECT, INSERT, UPDATE, DELETE"),
    (
        "chat_sync_account_throttle",
        "SELECT, INSERT, UPDATE, DELETE",
    ),
    ("chat_sync_accounts", "SELECT, INSERT, UPDATE, DELETE"),
    ("chat_sync_conversations", "SELECT, INSERT, UPDATE, DELETE"),
    ("chat_sync_listings", "SELECT, INSERT, UPDATE, DELETE"),
    ("cloud_image_intents", "SELECT"),
    ("conversation_dispatches", "SELECT, INSERT, UPDATE"),
    ("conversations", "SELECT, INSERT, UPDATE, DELETE"),
    ("drafts", "SELECT, INSERT, UPDATE, DELETE"),
    ("events", "SELECT"),
    ("execution_contracts", "SELECT, INSERT"),
    ("execution_profile_binding_revisions", "SELECT, INSERT"),
    ("execution_profile_bindings", "SELECT, INSERT"),
    ("execution_profile_revisions", "SELECT, INSERT"),
    ("fs_snapshots", "SELECT, INSERT, DELETE"),
    ("history_index_segments", "SELECT, INSERT, DELETE"),
    ("history_index_words", "SELECT, INSERT, DELETE"),
    ("history_sync_cursors", "SELECT, INSERT, UPDATE, DELETE"),
    ("image_gc_reconciliation_runs", "SELECT"),
    ("imported_sessions", "SELECT, INSERT, UPDATE"),
    (
        "inbound_login_mailbox_owners",
        "SELECT, INSERT, UPDATE, DELETE",
    ),
    ("login_requests", "SELECT, INSERT, UPDATE"),
    ("manager_session_installers", "SELECT, INSERT"),
    ("org_executor_policies", "SELECT"),
    ("person_passkeys", "SELECT, INSERT, UPDATE"),
    ("policy_decision_log", "SELECT, INSERT"),
    ("session_prompt_snapshots", "SELECT, INSERT"),
    ("voice_call_records", "SELECT, INSERT, UPDATE"),
];

/// `task_operations`: the durable operations of a task (Graph-Workflows.md,
/// "Shared operation API"). `TaskOperationStore` (the REST operation
/// handlers) inserts an operation exclusively, reads and lists a task's
/// operations, and advances one by compare-and-swap on its revision, each
/// statement in the owning org's signed tenant transaction. Nothing hosted
/// deletes an operation (rows go with their task through the `task_id`
/// foreign key's cascade), so the request role gets no DELETE; the text key
/// has no sequence.
///
/// Unlike the class R relations above, the product background login
/// (`ah_session_delivery_worker`) has two consumers across organizations, and
/// both only READ, each through one SELECT-only policy scoped to that login:
///
/// * the operation orphan sweep reads operations past `pending`
///   ([`ah_local_db::HOSTED_SWEEP_POLICY`],
///   [`ah_local_db::HOSTED_SWEEP_POLICY_PREDICATE`]);
/// * the operation progress driver's scan lists unsettled operations
///   ([`ah_local_db::HOSTED_PROGRESS_POLICY`],
///   [`ah_local_db::HOSTED_PROGRESS_POLICY_PREDICATE`]). Every write the
///   driver then makes runs on the request login, in a transaction signed for
///   the operation's own organization, as the hosted organization-deletion
///   sweeper does — so the background login needs no write authority here.
///
/// The login holds a column-level SELECT of exactly
/// [`ah_local_db::HOSTED_BACKGROUND_OPERATION_COLUMNS`] — the identifying,
/// status, bound-session and creation columns both passes decide on — and
/// nothing else: no table-wide SELECT, so the cross-organization read never
/// reaches an operation's document, claim, lease or wait registration, which
/// only a transaction signed for the operation's organization reads. The
/// platform worker it inherits from gets nothing. The real-hosted boot check
/// (`validate_real_hosted_task_operations_posture`) asserts the same.
const TASK_OPERATIONS_REQUEST_PRIVILEGES: &str = "SELECT, INSERT, UPDATE";

/// `workspace_feed_events`: the workspace event log (Coordinator-Agent.md
/// "What it is fed"; EP17). Its hosted writer is the session producer,
/// `ah_local_db::workspace_feed::mirror_session_event`, which runs inside
/// every `session_events` insert: it reads the session's organization and
/// workspace, takes the workspace's advisory append lock, reads the log's
/// head (`MAX(seq)`) and inserts the event with `ON CONFLICT DO NOTHING`.
/// So each writer needs SELECT and INSERT, and nothing rewrites or deletes
/// the log, so no principal gets UPDATE or DELETE; the composite text key
/// has no sequence.
///
/// Two logins insert `session_events`:
///
/// * the request login, through the durable-delivery journal's history
///   projections in the owning org's signed tenant transaction
///   (`SessionDeliveryStore::for_database`), so the tenant floor admits its
///   own organization's rows only;
/// * the product background login (`ah_session_delivery_worker`), which
///   records session events across organizations for the sessions the
///   platform worker's `sessions` policy shows it. It gets SELECT and
///   INSERT through the one named policy `ah_session_delivery_worker`,
///   constant `true` like the delivery journal's sources.
///
/// The platform worker it inherits from gets nothing. The request-side
/// session store appends in the session organization's signed tenant
/// transaction (`SessionEventStore::for_database`); a session event written
/// unsigned finds no session row under the `sessions` tenant floor, and its
/// mirror reports that as a logged error. The real-hosted
/// boot check (`validate_real_hosted_workspace_feed_events_posture`)
/// asserts the same posture.
const WORKSPACE_FEED_EVENTS_REQUEST_PRIVILEGES: &str = "SELECT, INSERT";

/// Background-login privileges on `workspace_feed_events`, through its
/// constant-`true` `ah_session_delivery_worker` policy: the session producer
/// and the commit sweep append across organizations, so SELECT and INSERT,
/// as for the request login (see [`WORKSPACE_FEED_EVENTS_REQUEST_PRIVILEGES`]).
const WORKSPACE_FEED_EVENTS_DELIVERY_PRIVILEGES: &str = "SELECT, INSERT";

/// `task_wait_events`: the events delivered to a task for its `wait`
/// operations (Graph-Workflows.md, "Shared operation API").
/// `TaskWaitEventStore` (the REST wait-event and operation handlers, and the
/// operation progress driver acting for one organization) buffers a delivery,
/// consumes an event for a wait by conditional UPDATE, lists a task's events,
/// and purges events past the retention horizon by DELETE inside delivery,
/// each statement in the owning org's signed tenant transaction, so the
/// request role gets all four privileges. The text key has no sequence.
///
/// No worker principal has a consumer — the progress driver consumes events
/// with request authority signed for the wait's organization — so neither
/// worker receives any authority, as for the class R relations above.
/// Maintenance keeps its gated SELECT. The real-hosted boot check
/// (`validate_real_hosted_task_wait_events_posture`) asserts the same.
const TASK_WAIT_EVENTS_REQUEST_PRIVILEGES: &str = "SELECT, INSERT, UPDATE, DELETE";

/// `workflow_runs`: the durable workflow-graph runs of a task
/// (Graph-Workflows.md, "Lowering and durable execution"; GW4).
/// `WorkflowRunStore` (the REST workflow-run handlers, and the operation
/// progress driver's run pass acting for one organization) inserts a run
/// exclusively, reads and lists a task's runs, and commits each controller
/// step by compare-and-swap on the run's revision, each statement in the
/// owning org's signed tenant transaction. Nothing hosted deletes a run (rows
/// go with their task through the foreign key's cascade), so the request role
/// gets no DELETE; the text key has no sequence.
///
/// The product background login (`ah_session_delivery_worker`) has one
/// consumer across organizations, the progress driver's run scan, which only
/// READS: one SELECT-only policy scoped to that login
/// ([`ah_local_db::HOSTED_RUN_PROGRESS_POLICY`],
/// [`ah_local_db::HOSTED_RUN_PROGRESS_POLICY_PREDICATE`]: runs that are
/// running or blocked) and a column-level SELECT of exactly
/// [`ah_local_db::HOSTED_BACKGROUND_RUN_COLUMNS`], never the pinned
/// definition, the asset bundle or the run document. Every write the driver
/// then makes runs on the request login, signed for the run's organization.
/// The platform worker gets nothing; maintenance keeps its gated SELECT. The
/// real-hosted boot check (`validate_real_hosted_workflow_runs_posture`)
/// asserts the same.
const WORKFLOW_RUNS_REQUEST_PRIVILEGES: &str = "SELECT, INSERT, UPDATE";

/// `workflow_node_instances`: the node instances a run's controller
/// materialized (GW4). They are written only in the transaction that commits
/// their run's step — inserted when materialized, updated as they advance —
/// in the owning org's signed tenant transaction; nothing hosted deletes one
/// (rows go with their run through the cascade). No worker principal has a
/// consumer: the progress driver reads a run's instances with request
/// authority signed for the run's organization. Maintenance keeps its gated
/// SELECT. The real-hosted boot check
/// (`validate_real_hosted_workflow_node_instances_posture`) asserts the same.
const WORKFLOW_NODE_INSTANCES_REQUEST_PRIVILEGES: &str = "SELECT, INSERT, UPDATE";

/// Product genesis tenant relations that no hosted serving path reads or
/// writes, so no serving principal gets any authority on them. Each takes the
/// forced tenant floor (the signed-org `ah_tenant_isolation` policy and the
/// gated `ah_maintenance_read` policy), maintenance keeps its gated SELECT,
/// and the request login, the platform worker and the delivery worker hold
/// nothing. Least privilege here also fails closed: a future hosted accessor
/// gets "permission denied" until it is designed, signed and granted, rather
/// than an unsigned read that silently sees no row.
///
/// Base-local tables (State-Persistence.md base schema), whose only accessors
/// are the SQLite local-mode stores:
///
/// * `agents`: `AgentStore`, used by the CLI task tracker
///   (`ah_core::DatabaseManager`) on the local SQLite database;
/// * `runtimes`: `RuntimeStore`, used the same way.
///
/// The hosted `sessions.agent_id`/`runtime_id` foreign keys still resolve:
/// PostgreSQL's referential-integrity checks run as the referenced table's
/// owner and are not subject to row security.
///
/// Durable-HA control-plane tables (Durable-Execution-State-and-HA.md §4),
/// whose stores run only in the local daemon on SQLite and in the HA check
/// harnesses on a genesis-only PostgreSQL database, never against a hosted
/// database converged here:
///
/// * `operations`: the operations outbox (`OperationsStore`);
/// * `shards`: team-shard ownership and fencing (`ShardStore`, and the
///   `SessionEventStore::append_fenced` epoch fence);
/// * `org_cell_routes`, `org_cell_route_cache`, `org_cell_route_history`: the
///   deferred org-to-cell directory (`OrgCellDirectory`).
///
/// Workspace event feed state (Coordinator-Agent.md "What it is fed"; EP17)
/// whose store has no hosted accessor yet:
///
/// * `workspace_feed_checkpoints`: per-subscriber consumption checkpoints
///   (`WorkspaceFeedStore::acknowledge`/`checkpoint`), used only by feed
///   subscribers, none of which runs on a hosted server yet. Whichever login
///   runs a hosted subscriber must be designed and granted here when that
///   wiring lands.
///
/// Remote LLM proxy authority (Remote-LLM-Proxy.md; migration
/// `20261018000001_llm_proxy_tokens`), whose REST routes are mounted on the
/// open server only (a remote proxy serves one user's or one team's devices;
/// hosted multi-tenant proxying is a non-goal):
///
/// * `llm_proxy_tokens`: device and service token digests;
/// * `llm_proxy_revoked_devices`: device revocations;
/// * `llm_proxy_registrations`: the proxy's CA fingerprint report;
/// * `llm_proxy_usage_bindings`: the owner each session's usage items were
///   bound to, which the hub reloads when it restarts (migration
///   `20261118000100_llm_proxy_usage_bindings`; LLM-Request-Capture.md
///   LRC-AREQ1, "A binding outlasts a hub restart");
/// * `llm_proxy_usage_records`: the proxy's usage records, kept when the
///   hub's `llm-proxy.persist-usage` is on (migration
///   `20261204001000_llm_proxy_usage_records`; LLM-Request-Capture.md
///   LRC-AREQ7);
/// * `credential_pool_claims`: the claim authority's reserve-to-consume
///   claims of credential pool members (migration
///   `20261119000300_credential_pool_claims`; Credentials-Management.md
///   VAR-AREQ3 and MAS-INV24), kept by the local daemon or open server that
///   is the claim owner.
///
/// Account limits dashboard state (Account-Limits-Dashboard.md; migration
/// `20261021000100_account_limits`), whose stores run in the local daemon and
/// on the open server only:
///
/// * `account_limit_windows`, `account_limit_observations`: usage-limit
///   windows and their history;
/// * `account_credential_facts`: per-device credential expiry facts;
/// * `account_limit_collector_state`, `account_limit_sync_cursors`,
///   `account_limit_sync_devices`: refresh and synchronization bookkeeping;
/// * `account_limit_device_rosters`, `account_limit_device_status`: what a hub
///   keeps of each device's registry and collector state (migration
///   `20261031000100_account_limit_hub_view`, milestone AL39).
/// * `account_limit_latest_bindings`: the latest binding decision per account
///   a remote proxy pushed to the hub (migration
///   `20261124000100_account_limit_latest_bindings`, milestone EWS10).
/// * `account_standings`: the hub's copy of each account's standing record
///   (Account-Onboarding.md § The standing record; migration
///   `20261115000100_account_standings`, milestone ASC2), served under the
///   same `/api/v1/account-limits` routes.
///
/// The cloud-session registry (Claude-Code-Web.md § Registry, CLD-AREQ1;
/// migration `20261125000100_cloud_sessions`), served under
/// `/api/v1/cloud-sessions` by the open server only:
///
/// * `cloud_sessions`: one record per Claude Code for web session.
///
/// The cloud-session watcher's state (Claude-Code-Web.md § Design: events and
/// waiting states, CLD-M4; migration `20261126000100_cloud_session_watch`),
/// kept by `ah cloud watch` in a device's own database and served by no
/// route:
///
/// * `cloud_session_watch`: what the watcher last published per session;
/// * `cloud_session_events`: its event log;
/// * `cloud_event_sink_checkpoints`: what each sink received.
///
/// The cloud-session launcher's records (Claude-Code-Web.md § Design:
/// preflight, launcher and depletion policy, CLD-M3; migration
/// `20261130000100_cloud_launcher`):
///
/// * `cloud_account_records`: preflight results and usage readings, shared
///   through `/api/v1/cloud-sessions` by the open server only;
/// * `cloud_launches`: the host gate's launch log, kept in a device's own
///   database and served by no route.
///
/// Learned prompt-cache lifetime samples (Inbox-Prioritization.md "Sources, in
/// order of precedence"; migration `20261024000600_cache_gap_samples`), which
/// the cache-warmth tracker persists in the local daemon and on the open
/// server only:
///
/// * `cache_gap_samples`: (idle gap, hit) pairs per surface and model.
///
/// Direct sessions' origins (Auto-Daemonization.md § AHR streaming upstream;
/// migration `20261029000100_direct_sessions`), whose registration route is
/// served by single-user servers only:
///
/// * `direct_sessions`: the device each direct session was registered from.
/// * `session_handles`: the name bindings of sessions (Session-Handles.md);
///   only SQLite stores claim them until milestone M7 serves them hosted.
/// * `session_responsibilities`: the responsibility labels bound to handles
///   (Session-Handles.md SH-AREQ9; migration
///   `20261129000100_session_responsibilities`), served where handles are.
///
/// The spend ledger (Spend-Circuit-Breakers.md "Database Tables"; migration
/// `20261107000500_spend_ledger`), which the turn settlement and pre-turn
/// gate of that plan read and write in the local daemon and on the open
/// server only:
///
/// * `spend_ledger_entries`: one row per settled LLM turn;
/// * `spend_window_rollups`: per-scope, per-window running totals;
/// * `spend_budget_overrides`: the audit log of approved top-ups.
///
/// The deletions of direct sessions their origin has not acknowledged
/// (Session-Activity-States.md § How an execution ends, decision 6;
/// migration `20261114000200_direct_session_deletions`), which only a
/// single-user server, the one that serves the reverse stream, keeps:
///
/// * `direct_session_deletions`: each deletion its origin has not
///   acknowledged yet.
///
/// Recording summaries (Session-Activity-States.md § "Recording summaries
/// are kept as recordings are written"; migration
/// `20261111000100_recording_summaries`), which only a single-user server,
/// listing sessions from their recordings, keeps:
///
/// * `recording_summaries`: each recording's fold and where it stopped.
///
/// The Manager's evaluation records (Manager-Agent.md § The evaluation
/// scheduler, "Across a restart"; migration
/// `20261112000100_manager_item_evaluations`), which only a server with a
/// Manager installed keeps, and no real-hosted server installs one yet:
///
/// * `manager_item_evaluations`: each waiting item's evaluation record.
///
/// The messages agents sent from an agent mailbox (Communication-Channels.md
/// EML-AREQ1; migration `20261113000100_email_agent_messages`), which only a
/// server polling a mailbox of its own keeps:
///
/// * `email_agent_messages`: each sent message's `Message-ID`, thread and
///   owner.
///
/// The first messages an agent sends to a new address and the addresses a
/// bounce or complaint suppressed (Communication-Channels.md EML-AREQ2;
/// migration `20261113000400_email_first_messages`), kept by the same server
/// and no other:
///
/// * `email_outbound_messages`: each first message, waiting on or sent after
///   its approval request.
/// * `email_suppressions`: the addresses an organization no longer writes to.
///
/// Write-gated connector proposals (Department-SaaS-Connectors.md § Approval
/// Proposals, "The proposal store is what runs"; migration
/// `20261113000900_connector_proposals`), a single-operator feature: a
/// multi-tenant server answers `404` on every proposal route, so no hosted
/// path reads or writes them:
///
/// * `connector_proposals`: each held call, its decision and its effect state;
/// * `connector_proposal_effects`: the effect log, one row per execution claim.
///
/// The record of each external thread an agent conducts, with the replies it
/// received (Communication-Channels.md EML-AREQ3; migration
/// `20261114000100_email_correspondence`), kept by the same server and no
/// other:
///
/// * `email_threads`: one row per thread: counterparty, whose turn, the next
///   follow-up, the outcome.
/// * `email_thread_replies`: each reply, new until its summary is recorded.
///
/// The persisted per-session wait state (Session-Activity-States.md; migration
/// `20261120000200_session_wait_state`), which the REST server keeps only
/// in a single-user deployment: serving it hosted needs request and
/// delivery-worker grants designed first, since both logins append session
/// events and the row is written in the append's transaction:
///
/// * `session_wait_state`: each session's projected wait state and the fold
///   it was projected from.
///
/// The record of the sessions a server deleted (REST-Service/API.md
/// `DELETE /api/v1/sessions/{id}`; migration `20261205000300_session_deletions`),
/// which only a single-user server writes, in the transaction that deletes a
/// session, and reads back when it starts; a multi-tenant server keeps no such
/// record:
///
/// * `session_deletions`: each deleted session's id, organization and time.
///
/// The recorded state of each workspace's spend circuit breaker
/// (Spend-Circuit-Breakers.md "Workspace-Template Circuit Breaker"; migration
/// `20261123000100_workspace_breaker_states`), which the dispatch gate writes
/// in the local daemon and on the open server only, like the ledger it reads:
///
/// * `workspace_breaker_states`: each workspace breaker window epoch's state.
///
/// The VCS activity metrics consumer's commit cache and last report
/// (VCS-Activity-Metrics.md "Computation and cost"; migration
/// `20261126001300_vcs_activity_metrics`), which only a single-tenant daemon
/// or server keeps: a multi-tenant server refuses to start with
/// `vcs-activity-metrics.enabled = true`, so no hosted path reads or writes
/// them:
///
/// * `vcs_activity_commits`: what the consumer read of each commit;
/// * `vcs_activity_reports`: the last pass's counts;
/// * `vcs_authors` and `vcs_author_features`: the author registry's stored
///   sources (migration `20261127000100_vcs_activity_authors`), which only
///   that consumer and the local `ah vcs-activity authors` read and write;
/// * `vcs_forge_lookups`: what that consumer's forge import asked each forge
///   (migration `20261127000200_vcs_activity_forge_import`).
///
/// Each organization's owner grants record (Extensions.md "Capability-bearing
/// parts and grants"; migration `20261127000300_extension_owner_grants`),
/// which the server's Extension install, approve and revoke routes write.
/// Installing an Extension on a multi-tenant server is not offered yet, so no
/// hosted path reads or writes it:
///
/// * `extension_owner_grants`: one organization's approvals and install
///   records.
///
/// The inbox cursors (REST-Service/API.md "Inbox cursors"; migration
/// `20261202000200_inbox_cursors`), each user's walk through the inbox. They
/// walk the inbox `session_wait_state` lists, which no hosted path serves, and
/// the cursor routes answer 404 on a multi-tenant server:
///
/// * `inbox_cursors`: each cursor's item, visited stack and version.
///
/// The GitHub-Channel project bindings (External-Conversation-Routing.md
/// "chat_project_bindings"; migration
/// `20261204000100_github_channel_postgres_stores`, FHA-M4), which a
/// single-owner server on PostgreSQL reads and writes on its main database.
/// No hosted path serves GitHub-Channel yet, so none reads or writes them:
///
/// * `chat_project_bindings`: each forge project's binding to an
///   organization's workspace.
///
/// The hub pre-warmer's warm-key claims (Durable-Execution-State-and-HA.md
/// § 10, FHA-AREQ8; migration `20261210100200_singleton_and_inventory_leases`,
/// FHA-M8), which only the predictive pre-warmer of a single-owner hub reads
/// and writes, on the hub's own database (`ah_local_db::PrewarmClaimStore`).
/// No hosted path pre-warms, so none reads or writes them. Until they were
/// listed here, nothing revoked the platform's schema-wide request grant on
/// them or forced their floor, so any request transaction read and rewrote
/// every organization's claims
/// (issues/2026-12-10-the-hosted-request-login-reads-and-writes-every-organizations-prewarm-claims.org):
///
/// * `prewarm_claims`: one row per warm key (a scheduled task's fire) with
///   the organization of that task. Its text key has no sequence.
///
/// The feed log itself, `workspace_feed_events`, has hosted writers and is
/// converged separately (see [`WORKSPACE_FEED_EVENTS_REQUEST_PRIVILEGES`]),
/// as are the commit sweep's own tables (see
/// [`WORKSPACE_FEED_SWEEP_PRIVILEGES`]).
///
/// The real-hosted boot posture check in
/// `crates/ah-rest-server/src/dependencies.rs` asserts the same posture,
/// except for `prewarm_claims`, which its list does not name yet: that change
/// is in `ah-rest-server` and is recorded in the issue above.
const UNSERVED_TENANT_TABLES: [&str; 59] = [
    "agents",
    "runtimes",
    "operations",
    "shards",
    "org_cell_routes",
    "org_cell_route_cache",
    "org_cell_route_history",
    "workspace_feed_checkpoints",
    "llm_proxy_tokens",
    "llm_proxy_revoked_devices",
    "llm_proxy_registrations",
    "llm_proxy_usage_bindings",
    "llm_proxy_usage_records",
    "credential_pool_claims",
    "account_limit_windows",
    "account_limit_observations",
    "account_credential_facts",
    "account_limit_collector_state",
    "account_limit_sync_cursors",
    "account_limit_sync_devices",
    "account_limit_device_rosters",
    "account_limit_device_status",
    "account_limit_latest_bindings",
    "account_standings",
    "cloud_sessions",
    "cloud_session_watch",
    "cloud_session_events",
    "cloud_event_sink_checkpoints",
    "cloud_account_records",
    "cloud_launches",
    "cache_gap_samples",
    "direct_sessions",
    "direct_session_deletions",
    "spend_ledger_entries",
    "spend_window_rollups",
    "spend_budget_overrides",
    "session_handles",
    "session_responsibilities",
    "recording_summaries",
    "manager_item_evaluations",
    "email_agent_messages",
    "email_outbound_messages",
    "email_suppressions",
    "connector_proposals",
    "connector_proposal_effects",
    "email_threads",
    "email_thread_replies",
    "session_wait_state",
    "session_deletions",
    "workspace_breaker_states",
    "vcs_activity_commits",
    "vcs_activity_reports",
    "vcs_authors",
    "vcs_author_features",
    "vcs_forge_lookups",
    "extension_owner_grants",
    "inbox_cursors",
    "chat_project_bindings",
    "prewarm_claims",
];

/// Product relations with no tenant column that no hosted serving path reads
/// or writes. They cannot take the forced tenant floor (it is keyed on a
/// tenant column), so convergence replaces their complete ACL with nothing:
/// every grantee but the owner loses every table and column privilege,
/// including the DML the platform migration grants the request role on every
/// table. A future hosted accessor gets "permission denied" until it is
/// designed and granted. The real-hosted boot check
/// (`validate_real_hosted_unserved_tenantless_relation`) asserts the same,
/// except for the three hub-HA relations below, which its list
/// (`REAL_HOSTED_UNSERVED_TENANTLESS_TABLES` in
/// `crates/ah-rest-server/src/dependencies.rs`) does not name yet: that change
/// is in `ah-rest-server` and is recorded in the issue below.
///
/// * `chat_webhook_deliveries`: the GitHub-Channel webhook delivery claims
///   (migration `20261204000100_github_channel_postgres_stores`, FHA-M4). A
///   delivery is claimed before it is routed to any organization, so the
///   relation has no tenant column.
///
/// The hub-HA relations of FHA-M8 (Durable-Execution-State-and-HA.md § 10;
/// migrations `20261210100100_session_owners` and
/// `20261210100200_singleton_and_inventory_leases`), which only a hub's
/// replicas read and write, on the hub's own database: the hub's node login
/// owns them there and keeps every privilege. A hosted server records no
/// session owner and takes no lease, because its `replica_node_id` is set only
/// in the `db-claimed` coordination mode, and that mode runs on a single-owner
/// PostgreSQL database alone and refuses one that carries the hosted security
/// layer. Until they were listed here, nothing revoked the platform's
/// schema-wide request grant on them, so any request transaction, signed for
/// any organization or for none, read every organization's session ids with
/// their owners and rewrote them, and took or released the hub's leases
/// (issues/2026-12-10-the-hosted-request-login-reads-and-writes-session-owners-and-the-hub-leases.org):
///
/// * `session_owners`: which replica owns each session, keyed by the session
///   id alone. Its rows belong to an organization only through the session
///   they name, so it has no tenant column for a floor. A hosted request
///   transaction that were ever given an owner node to record (the session
///   insert writes the row in its own transaction) is refused rather than
///   writing it;
/// * `singleton_leases`: the fenced lease of each job one replica of a
///   deployment runs at a time;
/// * `inventory_leases`: the fenced lease of each cloud account's inventory
///   worker (Durable-HA M17), with the account's shared list budget.
///
/// `server_nodes` has no tenant column either but is served (the gateway's
/// [`SERVER_NODES_GATEWAY_PRIVILEGES`]), so it is converged on its own.
const UNSERVED_TENANTLESS_TABLES: [&str; 4] = [
    "chat_webhook_deliveries",
    "session_owners",
    "singleton_leases",
    "inventory_leases",
];

/// The workspace feed's commit sweep (Coordinator-Agent.md "What it is fed";
/// EP17), which the server starts at boot
/// (`ah_rest_server::workspace_feed_sweep::start_commit_sweep`). It is
/// tenant-global background work: it reads every organization's enrolled
/// workspaces and records into every organization's log, so it runs on the
/// product background login (`ah_session_delivery_worker`), never on a signed
/// request. Its statements (`ah_local_db::WorkspaceFeedStore`):
///
/// * `workspace_feed_repositories`: the producer's repository baselines. A
///   first sweep inserts one (`ON CONFLICT DO NOTHING`) and every sweep reads
///   whether it exists, so SELECT and INSERT;
/// * `workspace_feed_refs`: the last tip recorded per tracked branch. A
///   baseline inserts the tips, a ref update reads the tip it expects,
///   upserts the new one (`ON CONFLICT DO UPDATE`) and deletes the tip of a
///   deleted branch, so SELECT, INSERT, UPDATE and DELETE;
/// * `workspace_feed_events`: the appends (SELECT and INSERT, already the
///   background login's for the session producer, see
///   [`WORKSPACE_FEED_EVENTS_REQUEST_PRIVILEGES`]);
/// * `workspaces`: SELECT of the enrolled workspaces that accepted a revision
///   only, through the one named policy
///   [`ah_local_db::HOSTED_WORKSPACE_FEED_SWEEP_POLICY`].
///
/// The two tables here take the forced tenant floor with exactly these
/// privileges for the background login, through the one named policy
/// `ah_session_delivery_worker` (constant `true`, like the feed log's), and
/// no request, platform-worker or other authority: no request path reads or
/// writes the producer's state. Every key of both tables leads with `org_id`
/// (migration `20261015000004_workspace_feed_org_keys`). The real-hosted boot
/// check (`validate_real_hosted_workspace_feed_sweep_posture`) asserts the
/// same.
const WORKSPACE_FEED_SWEEP_PRIVILEGES: [(&str, &str); 2] = [
    ("workspace_feed_repositories", "SELECT, INSERT"),
    ("workspace_feed_refs", "SELECT, INSERT, UPDATE, DELETE"),
];

/// The repository state fetcher's model (`specs/Repository-State-Fetcher.md`
/// § "The published model"; RSF-M1, migration
/// `20261120000400_repository_fetcher`), written by
/// `ah_local_db::RepositoryFetcherStore`. Like the commit sweep's state it is
/// tenant-global background work, so it runs on the product background login
/// and takes the same posture through the same convergence:
///
/// * `repository_remotes`: a remote's registration (INSERT, `ON CONFLICT DO
///   UPDATE`), its round results (UPDATE), reads (SELECT) and the deletion of
///   a retired remote (DELETE);
/// * `repository_remote_branches`: a round upserts and deletes branch tips,
///   and the retirement deletes them;
/// * `repository_checkout_remotes`: checkout mappings are upserted, read and
///   deleted when a checkout disappears or its remote is retired;
/// * `repository_fetcher_interests` (migration
///   `20261121000100_repository_fetcher_interests_keeps`): a consumer's
///   interest is upserted, read by the scheduler, released and deleted when
///   it expires or its remote is retired;
/// * `repository_fetcher_keeps` (same migration): a retained commit is
///   inserted (`ON CONFLICT DO NOTHING`), read, released and deleted with its
///   remote.
///
/// No request, platform-worker or other authority: no request path reads or
/// writes the model. Every key leads with `org_id`. The real-hosted boot
/// check (`REAL_HOSTED_REPOSITORY_FETCHER_TABLES`) asserts the same.
const REPOSITORY_FETCHER_PRIVILEGES: [(&str, &str); 5] = [
    ("repository_remotes", "SELECT, INSERT, UPDATE, DELETE"),
    (
        "repository_remote_branches",
        "SELECT, INSERT, UPDATE, DELETE",
    ),
    (
        "repository_checkout_remotes",
        "SELECT, INSERT, UPDATE, DELETE",
    ),
    (
        "repository_fetcher_interests",
        "SELECT, INSERT, UPDATE, DELETE",
    ),
    ("repository_fetcher_keeps", "SELECT, INSERT, UPDATE, DELETE"),
];

/// Every owned serial sequence of the [`UNSERVED_TENANT_TABLES`], as
/// `(table, column)`. Nothing hosted inserts into those tables, so convergence
/// strips every non-owner grantee from each sequence, including the request
/// USAGE/SELECT the platform's schema-wide pass grants. A missing entry leaves
/// the request role that USAGE and the hosted boot check refuses every hosted
/// server (`sequence_acl=false`), as happened for `session_handles.id`
/// (`20261107000300_session_handles`), `cloud_session_events.seq` (CLD-M4) and
/// `cloud_launches.launch_id` (CLD-M3, `20261130000100_cloud_launcher`). The
/// unit test `every_migration_owned_sequence_is_converged` checks this list
/// against the sequences a fresh product migration creates.
const UNSERVED_TENANT_SEQUENCES: [(&str, &str); 6] = [
    ("agents", "id"),
    ("runtimes", "id"),
    ("session_handles", "id"),
    ("cloud_session_events", "seq"),
    ("cloud_launches", "launch_id"),
    ("chat_project_bindings", "id"),
];

/// Request-role privileges on `share_grants` (Session-Sharing permalink
/// capability grants). `ShareGrantStore` mints (INSERT), lists and checks
/// ownership (SELECT) and revokes by setting `revoked_at` (UPDATE), each in
/// the owning org's signed tenant transaction. Nothing deletes a grant, so
/// the request role gets no DELETE. The one cross-org read, permalink
/// resolution, goes through the SECURITY DEFINER resolver converged by
/// [`converge_share_grant_resolver`], never through a table grant.
const SHARE_GRANTS_REQUEST_PRIVILEGES: &str = "SELECT, INSERT, UPDATE";

/// Request-role privileges on `resource_intents`, the Task-Resource-Management
/// write-ahead ledger (Task-Resource-Management.md §2). Its only hosted
/// accessor is the REST branch ledger (`TenantResourceIntentStore`, from the
/// `POST /branches` and `DELETE /branches/{id}` handlers): it commits an intent
/// before allocation (INSERT), records the branch identity and advances the
/// intent to `terminating`/`terminated` (UPDATE), and reads its own org's
/// intents (SELECT), each in the owning org's signed tenant transaction and
/// always writing that org as `owner_org_id`. Nothing hosted deletes an
/// intent, so the request role gets no DELETE. The text id has no sequence.
///
/// The tenant column is the nullable [`RESOURCE_INTENTS_TENANT_COLUMN`]: NULL
/// marks a local daemon or deployment-level intent, and such a row matches no
/// signed organization, so no request transaction can see or change it. The
/// reconciler/reaper that consumes the ledger deployment-wide runs only in the
/// local daemon on its SQLite database (Task-Resource-Management.md §7); no
/// hosted reaper exists, so neither worker principal gets any authority.
/// Maintenance keeps its gated SELECT. The real-hosted boot posture check in
/// `crates/ah-rest-server/src/dependencies.rs` asserts the same posture.
const RESOURCE_INTENTS_REQUEST_PRIVILEGES: &str = "SELECT, INSERT, UPDATE";

/// The organization column of `resource_intents`
/// (see [`RESOURCE_INTENTS_REQUEST_PRIVILEGES`]).
const RESOURCE_INTENTS_TENANT_COLUMN: &str = "owner_org_id";

/// Table-level request-role privileges on `resource_branches`, the
/// Task-Resource-Management ledger's ownership roots (every
/// `resource_intents` row references one, `ON DELETE CASCADE`). Its hosted
/// accessors are the REST branch ledger (`TenantResourceIntentStore`:
/// `ensure_branch` inserts the branch, and `commit_intent` checks that its
/// own branch exists) and `SessionObligationStore`'s continuation admission
/// (the resource-plan branch insert and its ownership check), each in the
/// owning org's signed tenant transaction and always writing that org as
/// `owner_org_id`. Nothing hosted deletes a branch, so the request role gets
/// no DELETE: a DELETE would cascade to the branch's intents as the table
/// owner, around the intents' own row security. The text id has no sequence.
///
/// The tenant column is the nullable [`RESOURCE_BRANCHES_TENANT_COLUMN`]
/// (NULL marks a local daemon, CLI or deployment-level branch, which no
/// signed organization matches). No hosted reaper exists, so neither worker
/// principal gets any authority, and maintenance keeps its gated SELECT. The
/// real-hosted boot posture check in `crates/ah-rest-server/src/dependencies.rs`
/// asserts the same posture.
const RESOURCE_BRANCHES_REQUEST_PRIVILEGES: &str = "SELECT, INSERT";

/// Column-level request-role privileges on `resource_branches`. The only
/// hosted UPDATEs write `last_seen`: `ensure_branch`'s conflict arm refreshes
/// it, and `mark_terminating` row-locks the owning branch with
/// `SET last_seen = last_seen`. Granting UPDATE on that column alone keeps a
/// request from renaming a branch, rewriting `created_at` or re-owning one
/// (the tenant policy's WITH CHECK would also refuse the last).
///
/// [`converge_forced_tenant_isolation`] revokes every table AND column grant
/// of every non-owner grantee first, so this grant is issued after it on
/// every run and the converged column ACL is exactly this one entry: a stale
/// or widened column grant cannot survive convergence, and the narrow one is
/// always restored.
const RESOURCE_BRANCHES_REQUEST_COLUMN_PRIVILEGES: &str = "UPDATE (last_seen)";

/// The organization column of `resource_branches`
/// (see [`RESOURCE_BRANCHES_REQUEST_PRIVILEGES`]).
const RESOURCE_BRANCHES_TENANT_COLUMN: &str = "owner_org_id";

/// Table-level request-role privileges on `workspaces`, the workspace catalog
/// (OT1: `org_id` plus a nullable `team_id` sub-scope; WA1: the `ws_<ULID>`
/// identity and its enrollment). Its hosted accessors all run inside the
/// owning org's signed transaction: the platform's commercial team-management
/// handlers (`ah-platform-api` `team_management_handlers`) list the org's rows
/// and move one between teams (`UPDATE workspaces SET team_id`), and the
/// product catalog API (`ah-rest-server` `handlers::workspaces`) creates a
/// workspace, registers an enrolled identity, records or revokes an
/// enrollment, and deletes a workspace (`DELETE /api/v1/workspaces/{id}`,
/// which needs workspace-administration permission on the owning team). So
/// the request role may read, insert and delete its org's rows and use
/// `workspaces_id_seq` (see the sequence grant in the convergence below); the
/// tenant policy confines every one of those statements to the signed org.
/// One tenant-global consumer exists: the workspace feed's commit sweep, on
/// the product background login, which reads the enrolled workspaces that
/// accepted a revision and nothing else, SELECT only, through the one named
/// policy [`ah_local_db::HOSTED_WORKSPACE_FEED_SWEEP_POLICY`] (see
/// [`WORKSPACE_FEED_SWEEP_PRIVILEGES`]). The platform worker gets nothing, and
/// maintenance keeps its gated SELECT. The real-hosted boot posture check in
/// `crates/ah-rest-server/src/dependencies.rs` asserts the same posture.
const WORKSPACES_REQUEST_PRIVILEGES: &str = "SELECT, INSERT, DELETE";

/// Column-level request-role privileges on `workspaces`: the team move writes
/// `team_id`, and an enrollment and its revocation write the enrollment
/// columns. A request can neither rename a workspace, change its identity nor
/// re-home it to another organization (the tenant policy's WITH CHECK would
/// also refuse the last). [`converge_forced_tenant_isolation`] revokes every
/// table and column grant first, so this grant is issued after it on every run
/// and the converged column ACL is exactly these entries.
const WORKSPACES_REQUEST_COLUMN_PRIVILEGES: &str = "UPDATE (team_id, enrollment_state, \
     source_kind, source_repository, source_path, source_revision, source_materializer, \
     enrolled_by, enrolled_at, unenrolled_by, unenrolled_at)";

/// Background-login privileges on `workspaces`: the workspace feed's commit
/// sweep reads the enrolled workspaces that accepted a revision, and nothing
/// else, through the one SELECT-only policy
/// [`ah_local_db::HOSTED_WORKSPACE_FEED_SWEEP_POLICY`].
const WORKSPACES_DELIVERY_PRIVILEGES: &str = "SELECT";

/// Request-role privileges on `executor_features`, the executor capability
/// inventory (Executor-Enrollment.md §6.8 "Feature-set storage"). Every row is
/// stamped with the organization its executor's issued SVID authorizes, and
/// the relation takes the forced tenant floor keyed on that `org_id`. The
/// request accessors are hosted placement (`POST /tasks/{id}/sub-sessions`
/// with `requires`) and the placement dry run, which read it inside the
/// requesting org's signed transaction; nothing on the request path writes an
/// inventory, so the request role may only read it and can neither forge nor
/// erase an executor's capabilities.
const EXECUTOR_FEATURES_REQUEST_PRIVILEGES: &str = "SELECT";

/// Privileges of the dedicated executor-gateway login
/// ([`ah_local_db::hosted_executor_gateway_role`]) on `executor_features`.
/// The gateway replaces an executor's inventory on `Hello` (DELETE of that
/// executor's rows for the SVID's organization, then INSERT stamped with that
/// organization) and clears it on disconnect (DELETE); a DELETE's WHERE clause
/// needs SELECT. It updates rows in place only to apply a heartbeat's health
/// diff (Executor-Enrollment M8.e), which writes the health columns alone, so
/// its UPDATE is the column-level
/// [`ah_local_db::HOSTED_EXECUTOR_FEATURES_GATEWAY_UPDATE_COLUMNS`] grant, not a
/// table privilege: it can never re-stamp a row's organization, executor,
/// version, attributes or scope.
///
/// A gateway cannot sign an org context, and one connection serves exactly
/// the org its SVID names, so it writes through the cross-organization
/// [`ah_local_db::HOSTED_EXECUTOR_FEATURES_GATEWAY_POLICY`], scoped to the
/// gateway login alone. The policy and grants never sit on the platform
/// worker, whose relation registry the platform audits as exact.
const EXECUTOR_FEATURES_GATEWAY_PRIVILEGES: &str = "SELECT, INSERT, DELETE";

/// Privileges of the executor-gateway login on `server_nodes`, the replica
/// registry (Durable-Execution-State-and-HA.md §4 `server_nodes`). The gateway
/// registers its node before accepting connections (`INSERT ... ON CONFLICT
/// (node_id) DO UPDATE`, whose conflict target needs SELECT) and heartbeats
/// it (UPDATE). Nothing hosted deletes a node. The relation carries no tenant
/// column and no row-level security; its only hosted accessor is the gateway,
/// so convergence strips every other grantee, the request role included.
const SERVER_NODES_GATEWAY_PRIVILEGES: &str = "SELECT, INSERT, UPDATE";

/// Privileges of the executor-gateway login on `executor_gateways`, the
/// connection-ownership relation (Durable-Execution-State-and-HA.md §4, axis
/// 2), one lease per `(cell_id, executor_id, org_id)`. The gateway ensures a
/// row (INSERT ... ON CONFLICT DO NOTHING), claims, renews and releases it
/// (UPDATE) and reads it back (SELECT). Nothing deletes a row. The request
/// role holds nothing: hosted readers reach their own organization's leases
/// only through the SECURITY DEFINER presence resolver
/// [`ah_local_db::HOSTED_EXECUTOR_GATEWAY_PRESENCE_FUNCTION`].
const EXECUTOR_GATEWAYS_GATEWAY_PRIVILEGES: &str = "SELECT, INSERT, UPDATE";

/// Table-level request-role privileges on `issued_svids`, the executor
/// enrollment record. Its signed request accessors are the enrollment service
/// (`record_issued` at redemption and rotation: INSERT; the self-enroll
/// idempotency check and rotation's own-org serial lookup: SELECT), placement
/// and the executor inventory (SELECT in the requesting org's signed
/// transaction), the platform's `require_org_executor` ownership check and the
/// share handler (SELECT) and the admin usage count (SELECT). Rows are revoked,
/// never deleted, so there is no DELETE.
const ISSUED_SVIDS_REQUEST_PRIVILEGES: &str = "SELECT, INSERT";

/// Column-level request-role privileges on `issued_svids`: the operator
/// revocation (`revoke_by_tenant_and_vm`) writes only `revoked_at`, so a
/// request can neither re-home an SVID to another organization, rebind it to
/// another executor, nor rewrite its owner or team scope (the tenant policy's
/// WITH CHECK would also refuse the first). [`converge_forced_tenant_isolation`]
/// revokes every table and column grant first, so this grant is issued after
/// it on every run and the converged column ACL is exactly this one entry.
const ISSUED_SVIDS_REQUEST_COLUMN_PRIVILEGES: &str = "UPDATE (revoked_at)";

/// Privileges of the executor-gateway login on `issued_svids`: it looks up the
/// SVID a connection presents, through its one SELECT-only
/// [`ah_local_db::HOSTED_ISSUED_SVIDS_GATEWAY_POLICY`], and writes nothing.
const ISSUED_SVIDS_GATEWAY_PRIVILEGES: &str = "SELECT";

/// Table-level privileges of the executor-gateway login on `commands`, the
/// durable command queue the platform registers (`rls.sql`
/// `tenant_tables[]`) and whose tenant and worker policies it owns. The
/// gateway claims the commands of the executors whose connections it holds
/// (`FOR UPDATE SKIP LOCKED`, which needs SELECT and UPDATE), advances them and
/// purges completed rows past retention (DELETE). It never enqueues one: that
/// is the session workflow's signed write through the delivery worker.
const COMMANDS_GATEWAY_PRIVILEGES: &str = "SELECT, DELETE";

/// Table-level privileges of the executor-gateway login on
/// `executor_credential_grants`, the sealed single-use credential grants a
/// durable `ExecuteAgent` command references instead of carrying credential
/// values (Durable-Execution-State-and-HA.md §4, "No long-lived secrets in
/// durable payloads"). The gateway redeems a grant for the executor whose
/// connection it terminates: it reads the grant together with its command
/// (SELECT) and burns it, which writes only
/// [`ah_local_db::HOSTED_CREDENTIAL_GRANTS_GATEWAY_UPDATE_COLUMNS`]. It never
/// creates, rebinds or deletes one (deleting a command cascades to its grant
/// as the owner).
const CREDENTIAL_GRANTS_GATEWAY_PRIVILEGES: &str = "SELECT";

/// Privileges of the product background login (`ah_session_delivery_worker`)
/// on `executor_credential_grants`. It dispatches hosted commands across
/// organizations: it installs a command's grant with the command (INSERT, and
/// the replacing upsert of a recovered dispatch, whose conflict target needs
/// SELECT and UPDATE) and deletes it when the command finishes (DELETE). The
/// request role holds nothing: no request path seals or redeems a grant.
const CREDENTIAL_GRANTS_DELIVERY_PRIVILEGES: &str = "SELECT, INSERT, UPDATE, DELETE";

/// Revoke the complete direct ACL of `table`: PUBLIC and every non-owner
/// grantee, including roles left behind by an older or interrupted rollout,
/// and every role that holds only column privileges. Revoking only today's
/// known principals would make startup correctly fail on drift but leave a
/// subsequent authoritative migration unable to repair it. A role holding only
/// column privileges appears in no relation ACL entry, so column ACL grantees
/// are revoked too (a table-level REVOKE ALL also revokes the role's column
/// privileges, as REVOKE ... FROM PUBLIC does for PUBLIC).
///
/// `table` must already be a quoted, schema-qualified identifier.
async fn revoke_complete_relation_acl(
    connection: &mut sqlx::PgConnection,
    table: &str,
) -> Result<(), sqlx::Error> {
    sqlx::raw_sql(&format!(
        "REVOKE ALL ON TABLE {table} FROM PUBLIC; \
         DO $ah_tenant_acl$ \
         DECLARE grantee_role name; \
         BEGIN \
           FOR grantee_role IN \
             SELECT DISTINCT role.rolname \
             FROM ( \
               SELECT privilege.grantee \
               FROM pg_catalog.pg_class relation \
               CROSS JOIN LATERAL aclexplode(COALESCE( \
                 relation.relacl, acldefault('r', relation.relowner))) privilege \
               WHERE relation.oid = '{table}'::regclass \
                 AND privilege.grantee <> relation.relowner \
               UNION \
               SELECT privilege.grantee \
               FROM pg_catalog.pg_attribute attribute \
               JOIN pg_catalog.pg_class relation ON relation.oid = attribute.attrelid \
               CROSS JOIN LATERAL aclexplode(attribute.attacl) privilege \
               WHERE attribute.attrelid = '{table}'::regclass \
                 AND privilege.grantee <> relation.relowner) grantee \
             JOIN pg_catalog.pg_roles role ON role.oid = grantee.grantee \
           LOOP \
             EXECUTE pg_catalog.format( \
               'REVOKE ALL ON TABLE {table} FROM %I', grantee_role); \
           END LOOP; \
         END $ah_tenant_acl$"
    ))
    .execute(&mut *connection)
    .await?;
    Ok(())
}

/// Drop every row-level security policy of `table`. Convergence owns the
/// complete policy set of each product relation it forces: dropping only the
/// expected names would leave a stale permissive policy able to OR around
/// tenant isolation.
///
/// `table` must already be a quoted, schema-qualified identifier.
async fn drop_every_policy(
    connection: &mut sqlx::PgConnection,
    table: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(&format!(
        "DO $ah_tenant_policy$ \
         DECLARE existing_policy name; \
         BEGIN \
           FOR existing_policy IN \
             SELECT policy.polname FROM pg_catalog.pg_policy policy \
             WHERE policy.polrelid = '{table}'::regclass \
           LOOP \
             EXECUTE pg_catalog.format( \
               'DROP POLICY %I ON {table}', existing_policy); \
           END LOOP; \
         END $ah_tenant_policy$"
    ))
    .execute(&mut *connection)
    .await?;
    Ok(())
}

/// SQL converging one product-owned LOGIN role the platform does not know:
/// the session delivery worker and the executor gateway.
///
/// A production migration login has CREATEROLE but is neither a superuser nor
/// a replication/BYPASSRLS administrator. It can establish the safe bits when
/// creating the role, but cannot issue ALTER ROLE ... NOSUPERUSER /
/// NOREPLICATION / NOBYPASSRLS. So the role is created with every privileged
/// bit disabled when it is missing, an existing role with any privileged bit
/// is refused before any membership changes, and only the ordinary
/// LOGIN/INHERIT attributes are converged.
///
/// Memberships are owned completely. Every parent role is revoked, and so is
/// every member edge except PostgreSQL 16's single implicit creator edge
/// (ADMIN, but neither INHERIT nor SET, granted by a bootstrap superuser),
/// which conveys no serving authority and is what lets a constrained creator
/// administer the role; more than one such edge is refused as ambiguous. Then
/// the role is granted exactly `parent` (with INHERIT and SET, without ADMIN)
/// when there is one.
///
/// `role_name` is the bare name, `role` and `parent` quoted identifiers, and
/// `label` the human name used in the refusal messages.
fn product_login_role_sql(
    role_name: &str,
    role: &str,
    label: &str,
    parent: Option<&str>,
) -> String {
    let inherit = if parent.is_some() {
        "INHERIT"
    } else {
        "NOINHERIT"
    };
    let grant_parent = parent
        .map(|parent| {
            format!("; GRANT {parent} TO {role} WITH ADMIN FALSE, INHERIT TRUE, SET TRUE")
        })
        .unwrap_or_default();
    format!(
        "DO $ah_product_role$ \
         DECLARE related_role name; role_is_safe boolean; \
                 compatible_creator_edges bigint; \
         BEGIN \
           IF NOT EXISTS (SELECT 1 FROM pg_catalog.pg_roles \
                          WHERE rolname = '{role_name}') THEN \
             CREATE ROLE {role} LOGIN NOSUPERUSER NOCREATEDB \
               NOCREATEROLE {inherit} NOREPLICATION NOBYPASSRLS; \
           END IF; \
           SELECT NOT rolsuper AND NOT rolcreatedb AND NOT rolcreaterole \
                    AND NOT rolreplication AND NOT rolbypassrls \
             INTO role_is_safe \
             FROM pg_catalog.pg_roles \
             WHERE rolname = '{role_name}'; \
           IF role_is_safe IS DISTINCT FROM TRUE THEN \
             RAISE EXCEPTION 'unsafe {label} role' \
               USING ERRCODE = '42501'; \
           END IF; \
           SELECT COUNT(*) INTO compatible_creator_edges \
             FROM pg_catalog.pg_auth_members membership \
             JOIN pg_catalog.pg_roles grantor ON grantor.oid = membership.grantor \
             WHERE membership.roleid = '{role}'::regrole \
               AND membership.admin_option \
               AND NOT membership.inherit_option \
               AND NOT membership.set_option \
               AND grantor.rolsuper; \
           IF compatible_creator_edges > 1 THEN \
             RAISE EXCEPTION 'ambiguous {label} creator membership' \
               USING ERRCODE = '42501'; \
           END IF; \
           FOR related_role IN \
             SELECT parent.rolname FROM pg_catalog.pg_auth_members membership \
             JOIN pg_catalog.pg_roles parent ON parent.oid = membership.roleid \
             WHERE membership.member = '{role}'::regrole \
           LOOP \
             EXECUTE pg_catalog.format( \
               'REVOKE %I FROM {role}', related_role); \
           END LOOP; \
           FOR related_role IN \
             SELECT member.rolname FROM pg_catalog.pg_auth_members membership \
             JOIN pg_catalog.pg_roles member ON member.oid = membership.member \
             JOIN pg_catalog.pg_roles grantor ON grantor.oid = membership.grantor \
             WHERE membership.roleid = '{role}'::regrole \
               AND NOT (membership.admin_option \
                        AND NOT membership.inherit_option \
                        AND NOT membership.set_option \
                        AND grantor.rolsuper) \
           LOOP \
             EXECUTE pg_catalog.format( \
               'REVOKE {role} FROM %I', related_role); \
           END LOOP; \
           IF EXISTS ( \
             SELECT 1 FROM pg_catalog.pg_auth_members membership \
             JOIN pg_catalog.pg_roles grantor ON grantor.oid = membership.grantor \
             WHERE membership.roleid = '{role}'::regrole \
               AND NOT (membership.admin_option \
                        AND NOT membership.inherit_option \
                        AND NOT membership.set_option \
                        AND grantor.rolsuper)) THEN \
             RAISE EXCEPTION 'unsafe {label} member role' \
               USING ERRCODE = '42501'; \
           END IF; \
         END $ah_product_role$; \
         ALTER ROLE {role} LOGIN {inherit}{grant_parent}"
    )
}

/// SQL converging the hosted badge service role
/// (`specs/Hosted-Tenant-Isolation.md`, class B;
/// [`ah_local_db::hosted_badge_service_role`]).
///
/// The role is NOLOGIN and NOINHERIT with every privileged attribute
/// disabled, and its memberships are owned completely: it has no parent
/// role, and its only member is the request role, through an edge with SET
/// but neither INHERIT nor ADMIN. So the request login holds none of the
/// badge role's privileges until a statement path assumes it explicitly with
/// `SET ROLE` (the badge service's own pool,
/// [`ah_local_db::connect_badge_service_pool`]); every other request
/// statement gets "permission denied" on the badge relations. As for the
/// product logins ([`product_login_role_sql`]), an existing role with a
/// privileged bit is refused before any membership changes, and PostgreSQL
/// 16's implicit creator edge (ADMIN only, granted by a bootstrap superuser)
/// is the one other member edge left in place.
///
/// `role_name` is the bare name; `role` and `request` are quoted identifiers.
fn badge_service_role_sql(role_name: &str, role: &str, request: &str) -> String {
    format!(
        "DO $ah_badge_role$ \
         DECLARE related_role name; role_is_safe boolean; \
         BEGIN \
           IF NOT EXISTS (SELECT 1 FROM pg_catalog.pg_roles \
                          WHERE rolname = '{role_name}') THEN \
             CREATE ROLE {role} NOLOGIN NOSUPERUSER NOCREATEDB \
               NOCREATEROLE NOINHERIT NOREPLICATION NOBYPASSRLS; \
           END IF; \
           SELECT NOT rolsuper AND NOT rolcreatedb AND NOT rolcreaterole \
                    AND NOT rolreplication AND NOT rolbypassrls \
             INTO role_is_safe \
             FROM pg_catalog.pg_roles \
             WHERE rolname = '{role_name}'; \
           IF role_is_safe IS DISTINCT FROM TRUE THEN \
             RAISE EXCEPTION 'unsafe badge service role' \
               USING ERRCODE = '42501'; \
           END IF; \
           FOR related_role IN \
             SELECT parent.rolname FROM pg_catalog.pg_auth_members membership \
             JOIN pg_catalog.pg_roles parent ON parent.oid = membership.roleid \
             WHERE membership.member = '{role}'::regrole \
           LOOP \
             EXECUTE pg_catalog.format( \
               'REVOKE %I FROM {role}', related_role); \
           END LOOP; \
           FOR related_role IN \
             SELECT member.rolname FROM pg_catalog.pg_auth_members membership \
             JOIN pg_catalog.pg_roles member ON member.oid = membership.member \
             JOIN pg_catalog.pg_roles grantor ON grantor.oid = membership.grantor \
             WHERE membership.roleid = '{role}'::regrole \
               AND NOT (membership.admin_option \
                        AND NOT membership.inherit_option \
                        AND NOT membership.set_option \
                        AND grantor.rolsuper) \
           LOOP \
             EXECUTE pg_catalog.format( \
               'REVOKE {role} FROM %I', related_role); \
           END LOOP; \
         END $ah_badge_role$; \
         ALTER ROLE {role} NOLOGIN NOINHERIT; \
         GRANT {role} TO {request} WITH ADMIN FALSE, INHERIT FALSE, SET TRUE"
    )
}

/// Converge the badge relations ([`ah_local_db::HOSTED_BADGE_RELATIONS`],
/// `specs/Hosted-Tenant-Isolation.md` class B): user-scoped data that crosses
/// tenants (one user's badge spans every organization they work in) and that
/// only the badge service reads or writes.
///
/// Each relation takes the forced floor of its scope (the tenant floor on
/// `org_id` for the ledger and the organization opt-out, the user floor for
/// the settings and the materialized rollups), which revokes every grant the
/// platform's schema-wide request grant gave, so the request role holds
/// nothing at all. The badge service role then gets one constant-`true`
/// policy scoped to it, `ah_badge_service`, and exactly its table
/// privileges; maintenance keeps its gated SELECT. As for the executor
/// gateway, the badge role has no EXECUTE on `current_org_id()` or
/// `current_user_id()`: PostgreSQL folds `floor_predicate OR true` before
/// execution, so the PUBLIC floor's call is never initialised for it, and a
/// non-constant badge policy would fail every badge statement.
///
/// `schema`, `security_schema`, `maintenance` and `badge` must already be
/// quoted identifiers.
async fn converge_badge_service(
    connection: &mut sqlx::PgConnection,
    schema: &str,
    security_schema: &str,
    maintenance: &str,
    badge: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(&format!("GRANT USAGE ON SCHEMA {schema} TO {badge}"))
        .execute(&mut *connection)
        .await?;
    for relation in ah_local_db::HOSTED_BADGE_RELATIONS {
        let table = format!("{schema}.\"{}\"", relation.table);
        match relation.scope {
            ah_local_db::HostedBadgeScope::Org => {
                converge_forced_tenant_isolation(
                    connection,
                    &table,
                    "org_id",
                    security_schema,
                    maintenance,
                )
                .await?;
            }
            ah_local_db::HostedBadgeScope::User => {
                converge_forced_user_isolation(connection, &table, security_schema, maintenance)
                    .await?;
            }
        }
        sqlx::raw_sql(&format!(
            "CREATE POLICY {policy} ON {table} TO {badge} USING (true) WITH CHECK (true); \
             GRANT {privileges} ON TABLE {table} TO {badge}; \
             GRANT SELECT ON TABLE {table} TO {maintenance}",
            policy = ah_local_db::HOSTED_BADGE_SERVICE_POLICY,
            privileges = relation.service_privileges,
        ))
        .execute(&mut *connection)
        .await?;
    }
    Ok(())
}

/// Converge one product-owned tenant relation to the common hosted tenant
/// floor: the complete direct ACL revoked, RLS enabled and FORCED, every
/// existing policy dropped, then exactly the signed-org `ah_tenant_isolation`
/// policy keyed by `tenant_column` and the SELECT-only, transaction-gated
/// `ah_maintenance_read` policy. Callers add only their relation-specific
/// worker policies and grants.
///
/// `tenant_column` is the relation's organization column: `org_id` for every
/// relation except `resource_intents` and `resource_branches`, whose nullable
/// `owner_org_id` makes a NULL-owner row match no signed organization, and
/// `issued_svids`, whose text `tenant` holds the organization in the same
/// canonical lowercase UUID form `current_org_id()` returns.
///
/// `table` must already be a quoted, schema-qualified identifier and
/// `tenant_column` a plain column name.
async fn converge_forced_tenant_isolation(
    connection: &mut sqlx::PgConnection,
    table: &str,
    tenant_column: &str,
    security_schema: &str,
    maintenance: &str,
) -> Result<(), sqlx::Error> {
    let predicate = format!("{tenant_column}::text = {security_schema}.current_org_id()");
    converge_forced_floor(
        connection,
        table,
        "ah_tenant_isolation",
        &predicate,
        maintenance,
    )
    .await
}

/// Converge one product-owned **user-scoped** relation to the forced user
/// floor: the same complete ACL revoke, ENABLE+FORCE row-level security and
/// policy reset as [`converge_forced_tenant_isolation`], with the PUBLIC
/// isolation policy [`ah_local_db::HOSTED_VAULT_USER_POLICY`] keyed on
/// `user_id = current_user_id()` (the platform's `ScopeKind::User` policy name
/// and predicate) instead of the organization, and the same gated,
/// SELECT-only `ah_maintenance_read` policy. A transaction that is not signed
/// for a user has a NULL `current_user_id()` and matches no row; a transaction
/// signed for an organization alone sees no user-scoped row either.
///
/// `table` must already be a quoted, schema-qualified identifier.
async fn converge_forced_user_isolation(
    connection: &mut sqlx::PgConnection,
    table: &str,
    security_schema: &str,
    maintenance: &str,
) -> Result<(), sqlx::Error> {
    let predicate = ah_local_db::hosted_vault_owner_predicate(security_schema);
    converge_forced_floor(
        connection,
        table,
        ah_local_db::HOSTED_VAULT_USER_POLICY,
        &predicate,
        maintenance,
    )
    .await
}

/// The forced floor both scopes share: revoke the complete direct ACL, ENABLE
/// and FORCE row-level security, drop every policy, then create exactly the
/// PUBLIC all-command `isolation_policy` (`USING` and `WITH CHECK` both
/// `predicate`) and the gated, SELECT-only `ah_maintenance_read` policy.
async fn converge_forced_floor(
    connection: &mut sqlx::PgConnection,
    table: &str,
    isolation_policy: &str,
    predicate: &str,
    maintenance: &str,
) -> Result<(), sqlx::Error> {
    revoke_complete_relation_acl(connection, table).await?;
    sqlx::query(&format!("ALTER TABLE {table} ENABLE ROW LEVEL SECURITY"))
        .execute(&mut *connection)
        .await?;
    sqlx::query(&format!("ALTER TABLE {table} FORCE ROW LEVEL SECURITY"))
        .execute(&mut *connection)
        .await?;
    drop_every_policy(connection, table).await?;
    sqlx::query(&format!(
        "CREATE POLICY {isolation_policy} ON {table} \
         USING ({predicate}) WITH CHECK ({predicate})"
    ))
    .execute(&mut *connection)
    .await?;
    sqlx::query(&format!(
        "CREATE POLICY ah_maintenance_read ON {table} FOR SELECT TO {maintenance} \
         USING (current_setting('ah.maintenance', true) = 'on')"
    ))
    .execute(&mut *connection)
    .await?;
    Ok(())
}

/// Create the RESTRICTIVE owner policy of one history relation
/// ([`ah_local_db::HOSTED_HISTORY_OWNER_POLICY`], Hosted-Tenant-Isolation.md
/// "Planned: tenant-scoped history (FSA12)"), after the relation's forced
/// tenant floor dropped every earlier policy: for every command, scoped to
/// the request role, the relation's owner predicate
/// ([`ah_local_db::hosted_history_owner_predicate_of`]) as both `USING` and
/// `WITH CHECK`. On a sync-state relation and `history_sync_cursors` it is
/// `owner_user_id = current_user_id()`: combined with the PUBLIC tenant
/// floor, a request reads and writes only the rows of the member its
/// transaction is signed for, within the signed organization, and a
/// transaction signed for the organization alone reaches none. On
/// `conversations` it also admits the tenant's coding sessions (owner `''`),
/// which a transaction signed for the organization alone reaches.
/// Maintenance's gated read is not restricted by it.
///
/// `relation` is the unquoted relation name; `table`, `security_schema` and
/// `request` must already be quoted identifiers.
async fn converge_history_owner_policy(
    connection: &mut sqlx::PgConnection,
    relation: &str,
    table: &str,
    security_schema: &str,
    request: &str,
) -> Result<(), sqlx::Error> {
    let predicate = ah_local_db::hosted_history_owner_predicate_of(relation, security_schema)
        .ok_or_else(|| {
            sqlx::Error::Protocol(format!(
                "{relation} is not a history relation with an owner"
            ))
        })?;
    sqlx::query(&format!(
        "CREATE POLICY {policy} ON {table} AS RESTRICTIVE FOR ALL TO {request} \
         USING ({predicate}) WITH CHECK ({predicate})",
        policy = ah_local_db::HOSTED_HISTORY_OWNER_POLICY,
    ))
    .execute(&mut *connection)
    .await?;
    Ok(())
}

/// Converge the vault-sync relations ([`ah_local_db::HOSTED_VAULT_RELATIONS`],
/// Platform-Login-and-Credential-Sync.md "Hosted vault storage").
///
/// The product genesis creates them and the platform's `ah-vault-sync` is
/// their only hosted accessor, which signs every statement: the personal
/// relations for the request's user, the organization relations for the
/// organization and the user. So product convergence owns their posture, like
/// every other product relation the platform router reaches (`workspaces`):
///
/// * a personal relation takes the forced user floor
///   ([`converge_forced_user_isolation`]);
/// * an organization relation takes the forced tenant floor on `org_id`, plus
///   RESTRICTIVE owner policies scoped to the request role
///   (`user_id = current_user_id()`): a request can touch only its own user's
///   devices and objects inside its organization, and write only its own
///   directory entries, while the directory stays readable organization-wide;
/// * the request role gets exactly the relation's table privileges and its
///   column-level UPDATE; DELETE, TRUNCATE, REFERENCES and TRIGGER are never
///   granted, because nothing hosted deletes a vault row;
/// * maintenance keeps its gated SELECT, and no worker principal holds
///   anything: no background path reads or writes the vault.
///
/// The ids are text, so there is no sequence. `schema`, `security_schema`,
/// `request` and `maintenance` must already be quoted identifiers.
async fn converge_vault_relations(
    connection: &mut sqlx::PgConnection,
    schema: &str,
    security_schema: &str,
    request: &str,
    maintenance: &str,
) -> Result<(), sqlx::Error> {
    let owner_predicate = ah_local_db::hosted_vault_owner_predicate(security_schema);
    for relation in ah_local_db::HOSTED_VAULT_RELATIONS {
        let table = format!("{schema}.\"{}\"", relation.table);
        match relation.scope {
            ah_local_db::HostedVaultScope::User => {
                converge_forced_user_isolation(connection, &table, security_schema, maintenance)
                    .await?;
            }
            ah_local_db::HostedVaultScope::Org => {
                converge_forced_tenant_isolation(
                    connection,
                    &table,
                    "org_id",
                    security_schema,
                    maintenance,
                )
                .await?;
            }
        }
        for (policy, command) in relation.owner_policies {
            let using = if command.has_using() {
                format!("USING ({owner_predicate}) ")
            } else {
                String::new()
            };
            sqlx::query(&format!(
                "CREATE POLICY {policy} ON {table} AS RESTRICTIVE FOR {command} TO {request} \
                 {using}WITH CHECK ({owner_predicate})",
                command = command.sql(),
            ))
            .execute(&mut *connection)
            .await?;
        }
        sqlx::raw_sql(&format!(
            "GRANT {privileges} ON TABLE {table} TO {request}; \
             GRANT SELECT ON TABLE {table} TO {maintenance}",
            privileges = relation.request_privileges,
        ))
        .execute(&mut *connection)
        .await?;
        if !relation.request_update_columns.is_empty() {
            sqlx::query(&format!(
                "GRANT UPDATE ({columns}) ON TABLE {table} TO {request}",
                columns = relation.request_update_columns.join(", "),
            ))
            .execute(&mut *connection)
            .await?;
        }
    }
    Ok(())
}

/// Give each NULL-owner `resource_branches` row whose intents all belong to
/// one organization that organization as its owner.
///
/// `resource_branches.owner_org_id` postdates the hosted branch ledger: a
/// branch the REST server committed before it (its intents already carry the
/// requesting org) has a NULL owner, which forced row security hides from
/// that org's own request transactions, so its obligation could no longer be
/// terminated. A branch is adopted only when it has at least one intent and
/// every intent names the same non-NULL owner; a local (NULL-owner) intent,
/// or intents of two organizations, leave it NULL. Rows that already have an
/// owner are never touched, so the pass is a no-op once applied.
///
/// This runs in the convergence transaction, before `resource_intents` and
/// `resource_branches` converge. FORCE ROW LEVEL SECURITY binds the relation
/// owner too, and a production migration login owns both relations without
/// being allowed to evaluate the tenant policy (`current_org_id()`), so the
/// statement is preceded by NO FORCE on both relations; the convergence of
/// each that follows in the same transaction forces it again, so no other
/// session ever observes the relaxed state. `table` and `intents_table` must
/// already be quoted, schema-qualified identifiers.
async fn adopt_unowned_resource_branches(
    connection: &mut sqlx::PgConnection,
    table: &str,
    intents_table: &str,
) -> Result<(), sqlx::Error> {
    sqlx::raw_sql(&format!(
        "ALTER TABLE {intents_table} NO FORCE ROW LEVEL SECURITY; \
         ALTER TABLE {table} NO FORCE ROW LEVEL SECURITY; \
         UPDATE {table} AS branch SET owner_org_id = owned.owner_org_id \
         FROM ( \
           SELECT intent.branch_id, (min(intent.owner_org_id::text))::uuid AS owner_org_id \
           FROM {intents_table} intent \
           GROUP BY intent.branch_id \
           HAVING count(*) = count(intent.owner_org_id) \
             AND count(DISTINCT intent.owner_org_id) = 1) owned \
         WHERE branch.id = owned.branch_id AND branch.owner_org_id IS NULL"
    ))
    .execute(&mut *connection)
    .await?;
    Ok(())
}

/// Own the complete direct ACL of the sequence backing `table.column`: revoke
/// PUBLIC and every non-owner grantee, including stale ones, the same way
/// [`converge_forced_tenant_isolation`] owns the relation ACL. Then grant
/// back exactly `grant` (`(privileges, role)`), if any, without grant option.
///
/// `table` must already be a quoted, schema-qualified identifier, `column` a
/// plain column name, and the role of `grant` a quoted identifier.
async fn converge_owned_sequence_acl(
    connection: &mut sqlx::PgConnection,
    table: &str,
    column: &str,
    grant: Option<(&str, &str)>,
) -> Result<(), sqlx::Error> {
    sqlx::raw_sql(&format!(
        "DO $ah_owned_sequence_acl$ \
         DECLARE sequence_name text; grantee_role name; \
         BEGIN \
           sequence_name := pg_catalog.pg_get_serial_sequence('{table}', '{column}'); \
           IF sequence_name IS NULL THEN \
             RAISE EXCEPTION '%.% has no owned sequence', '{table}', '{column}'; \
           END IF; \
           EXECUTE pg_catalog.format( \
             'REVOKE ALL ON SEQUENCE %s FROM PUBLIC', sequence_name); \
           FOR grantee_role IN \
             SELECT DISTINCT role.rolname \
             FROM pg_catalog.pg_class sequence \
             CROSS JOIN LATERAL aclexplode(COALESCE( \
               sequence.relacl, acldefault('s', sequence.relowner))) privilege \
             JOIN pg_catalog.pg_roles role ON role.oid = privilege.grantee \
             WHERE sequence.oid = sequence_name::regclass \
               AND privilege.grantee <> sequence.relowner \
           LOOP \
             EXECUTE pg_catalog.format( \
               'REVOKE ALL ON SEQUENCE %s FROM %I', sequence_name, grantee_role); \
           END LOOP; \
         END $ah_owned_sequence_acl$"
    ))
    .execute(&mut *connection)
    .await?;
    if let Some((privileges, role)) = grant {
        // `pg_get_serial_sequence` returns the name already quoted as needed;
        // the DO block above has proven it exists.
        let sequence: String = sqlx::query_scalar(&format!(
            "SELECT pg_catalog.pg_get_serial_sequence('{table}', '{column}')"
        ))
        .fetch_one(&mut *connection)
        .await?;
        sqlx::query(&format!(
            "GRANT {privileges} ON SEQUENCE {sequence} TO {role}"
        ))
        .execute(&mut *connection)
        .await?;
    }
    Ok(())
}

/// One SECURITY DEFINER SQL function that product convergence owns and whose
/// only caller is the request role.
struct RequestDefiner<'a> {
    /// Unqualified function name.
    name: &'a str,
    /// The parameter list, as written in `CREATE FUNCTION`.
    parameters: &'a str,
    /// The argument types alone, the function's identity for ACL statements.
    argument_types: &'a str,
    /// The RETURNS clause.
    result: &'a str,
    /// The pinned `search_path`.
    search_path: &'a str,
    /// The body.
    body: &'a str,
    /// The body's language: `sql` for the read-only resolvers, `plpgsql` for
    /// a definer that must lock, count and then write in order.
    language: &'a str,
    /// `STABLE` for a resolver that only reads; `VOLATILE` for one that
    /// writes.
    volatility: &'a str,
}

/// Converge one [`RequestDefiner`] in `schema`: a SECURITY DEFINER function of
/// the definer's language and volatility (a STABLE SQL resolver, or the
/// VOLATILE PL/pgSQL resource-ledger clearing function) with a pinned
/// `search_path`, owned by the NOLOGIN schema owner,
/// EXECUTE revoked from PUBLIC and every other grantee and granted only to the
/// `request` role passed in: the request role for every product resolver but
/// the gateway's session-placement predicate
/// ([`ah_local_db::HOSTED_GATEWAY_SESSION_PLACEMENT_FUNCTION`]), which only the
/// executor-gateway login executes. This mirrors the platform's
/// `invitation_by_token` resolver.
///
/// Convergence owns every routine of that name in `schema`: it drops them all
/// (a stale overload, a non-definer variant, a changed body or search path)
/// and recreates the exact function, so the ACL is rebuilt from nothing.
///
/// The function is created, and its ACL rebuilt, while the transaction runs
/// `SET LOCAL ROLE` to the schema owner, following the platform's
/// `invitation_by_token` / `user_memberships` helpers. The production
/// migration login is a CREATEROLE non-superuser holding the owner role with
/// SET but without INHERIT, so creating the function as the login and then
/// transferring ownership would leave the login unable to change the ACL: its
/// REVOKE/GRANT degrade to "no privileges could be revoked/granted" WARNINGs
/// and PUBLIC keeps the default EXECUTE. As the owner, every ACL statement
/// takes effect and records the owner as grantor.
///
/// Existing routines are dropped by whoever holds their owner's privileges:
/// the migration login drops what it can act for directly (everything, for a
/// superuser; routines the login itself owns otherwise), then the schema owner
/// drops the rest. A routine owned by any other role makes `DROP ROUTINE` fail,
/// so convergence fails closed rather than leaving an unknown overload.
///
/// Creating a function as the owner needs the owner's CREATE on `schema`. In
/// production the product schema is the platform schema, where the platform
/// migration already grants the owner USAGE and CREATE. Where it does not hold
/// CREATE (a layout whose platform catalog lives in another schema), the login
/// grants it for this transaction's creation only and revokes it afterwards,
/// so the schema ACL is left exactly as found.
///
/// The owner identity is transaction-local: `RESET ROLE` restores the login
/// after the final GRANT, and on any error the caller rolls the transaction
/// back, which discards the `SET LOCAL ROLE` (and any transient schema grant)
/// with it.
///
/// `schema`, `owner` and `request` must already be quoted identifiers.
async fn converge_request_definer(
    connection: &mut sqlx::PgConnection,
    schema: &str,
    owner: &str,
    request: &str,
    definer: &RequestDefiner<'_>,
) -> Result<(), sqlx::Error> {
    let RequestDefiner {
        name,
        parameters,
        argument_types,
        result,
        search_path,
        body,
        language,
        volatility,
    } = definer;
    let function = format!("{schema}.{name}");
    // `only_actable_owners` restricts the pass to routines whose owner's
    // privileges the current role holds; the final pass (as the schema owner)
    // takes every remaining routine and fails on a foreign owner.
    let drop_routines = |only_actable_owners: bool| {
        let owner_filter = if only_actable_owners {
            "AND pg_catalog.pg_has_role(current_user, routine.proowner, 'USAGE')"
        } else {
            ""
        };
        format!(
            "DO $ah_definer_routines$ \
             DECLARE existing_routine regprocedure; \
             BEGIN \
               FOR existing_routine IN \
                 SELECT routine.oid::regprocedure \
                 FROM pg_catalog.pg_proc routine \
                 WHERE routine.pronamespace = '{schema}'::regnamespace \
                   AND routine.proname = '{name}' \
                   {owner_filter} \
               LOOP \
                 EXECUTE pg_catalog.format('DROP ROUTINE %s', existing_routine); \
               END LOOP; \
             END $ah_definer_routines$"
        )
    };
    sqlx::raw_sql(&drop_routines(true)).execute(&mut *connection).await?;
    let owner_can_create: bool = sqlx::query_scalar(&format!(
        "SELECT pg_catalog.has_schema_privilege( \
           '{owner}'::regrole, '{schema}'::regnamespace, 'CREATE')"
    ))
    .fetch_one(&mut *connection)
    .await?;
    if !owner_can_create {
        sqlx::query(&format!("GRANT CREATE ON SCHEMA {schema} TO {owner}"))
            .execute(&mut *connection)
            .await?;
    }
    sqlx::query(&format!("SET LOCAL ROLE {owner}"))
        .execute(&mut *connection)
        .await?;
    sqlx::raw_sql(&drop_routines(false)).execute(&mut *connection).await?;
    sqlx::raw_sql(&format!(
        "CREATE FUNCTION {function}({parameters}) \
         RETURNS {result} \
         LANGUAGE {language} {volatility} SECURITY DEFINER \
         SET search_path = {search_path} \
         AS $ah_definer_body${body}$ah_definer_body$; \
         REVOKE ALL ON FUNCTION {function}({argument_types}) FROM PUBLIC; \
         DO $ah_definer_acl$ \
         DECLARE grantee_role name; \
         BEGIN \
           FOR grantee_role IN \
             SELECT DISTINCT role.rolname \
             FROM pg_catalog.pg_proc routine \
             CROSS JOIN LATERAL aclexplode(COALESCE( \
               routine.proacl, acldefault('f', routine.proowner))) privilege \
             JOIN pg_catalog.pg_roles role ON role.oid = privilege.grantee \
             WHERE routine.oid = '{function}({argument_types})'::regprocedure \
               AND privilege.grantee <> routine.proowner \
           LOOP \
             EXECUTE pg_catalog.format( \
               'REVOKE ALL ON FUNCTION {function}({argument_types}) FROM %I', grantee_role); \
           END LOOP; \
         END $ah_definer_acl$; \
         GRANT EXECUTE ON FUNCTION {function}({argument_types}) TO {request}; \
         RESET ROLE"
    ))
    .execute(&mut *connection)
    .await?;
    if !owner_can_create {
        sqlx::query(&format!("REVOKE CREATE ON SCHEMA {schema} FROM {owner}"))
            .execute(&mut *connection)
            .await?;
    }
    Ok(())
}

/// Converge the hosted permalink resolver
/// [`ah_local_db::HOSTED_SHARE_GRANT_RESOLVER_FUNCTION`] on `share_grants`.
///
/// A share token is a capability the grantee may hold from outside the owning
/// org, so resolution has no org context to sign and cannot read the forced-RLS
/// table directly. This mirrors the platform's `invitation_by_token` resolver
/// (see [`converge_request_definer`]). It is keyed by BOTH the permalink's
/// session id and token, returns only the scoped descriptor fields and only
/// for a grant that is neither revoked nor expired, and has no token-only or
/// listing form. Its owner reads the table through the SELECT-only
/// [`ah_local_db::HOSTED_SHARE_GRANT_RESOLVER_POLICY`] policy, which the
/// caller creates.
///
/// `schema`, `owner` and `request` must already be quoted identifiers.
async fn converge_share_grant_resolver(
    connection: &mut sqlx::PgConnection,
    schema: &str,
    owner: &str,
    request: &str,
) -> Result<(), sqlx::Error> {
    converge_request_definer(
        connection,
        schema,
        owner,
        request,
        &RequestDefiner {
            name: ah_local_db::HOSTED_SHARE_GRANT_RESOLVER_FUNCTION,
            parameters: ah_local_db::HOSTED_SHARE_GRANT_RESOLVER_ARGUMENTS,
            argument_types: "text, text",
            result: ah_local_db::HOSTED_SHARE_GRANT_RESOLVER_RESULT,
            search_path: ah_local_db::HOSTED_SHARE_GRANT_RESOLVER_SEARCH_PATH,
            body: ah_local_db::HOSTED_SHARE_GRANT_RESOLVER_BODY,
            language: "sql",
            volatility: "STABLE",
        },
    )
    .await
}

/// Converge the hosted webhook install resolvers
/// [`ah_local_db::HOSTED_GITHUB_INSTALL_RESOLVER_FUNCTION`] and
/// [`ah_local_db::HOSTED_GITLAB_INSTALL_RESOLVER_FUNCTION`] on
/// `chat_org_installs` (see [`converge_request_definer`]).
///
/// A forge webhook delivery arrives with no organization context, so the
/// request login cannot read the forced-RLS relation to find its install. The
/// GitHub resolver is keyed by the forge installation id, which the handler
/// reads only from a payload whose App-level `X-Hub-Signature-256` it has
/// already verified; the GitLab resolver by the hook URL's install id and
/// routing secret together. Each returns only `(install_id, org_id)`, and has
/// no secret-only or listing form. Their owner reads the relation through the
/// SELECT-only [`ah_local_db::HOSTED_CHAT_INSTALL_RESOLVER_POLICY`], which the
/// caller creates.
///
/// `schema`, `owner` and `request` must already be quoted identifiers.
async fn converge_chat_install_resolvers(
    connection: &mut sqlx::PgConnection,
    schema: &str,
    owner: &str,
    request: &str,
) -> Result<(), sqlx::Error> {
    converge_request_definer(
        connection,
        schema,
        owner,
        request,
        &RequestDefiner {
            name: ah_local_db::HOSTED_GITHUB_INSTALL_RESOLVER_FUNCTION,
            parameters: ah_local_db::HOSTED_GITHUB_INSTALL_RESOLVER_ARGUMENTS,
            argument_types: ah_local_db::HOSTED_GITHUB_INSTALL_RESOLVER_ARGUMENT_TYPES,
            result: ah_local_db::HOSTED_CHAT_INSTALL_RESOLVER_RESULT,
            search_path: ah_local_db::HOSTED_CHAT_INSTALL_RESOLVER_SEARCH_PATH,
            body: ah_local_db::HOSTED_GITHUB_INSTALL_RESOLVER_BODY,
            language: "sql",
            volatility: "STABLE",
        },
    )
    .await?;
    converge_request_definer(
        connection,
        schema,
        owner,
        request,
        &RequestDefiner {
            name: ah_local_db::HOSTED_GITLAB_INSTALL_RESOLVER_FUNCTION,
            parameters: ah_local_db::HOSTED_GITLAB_INSTALL_RESOLVER_ARGUMENTS,
            argument_types: ah_local_db::HOSTED_GITLAB_INSTALL_RESOLVER_ARGUMENT_TYPES,
            result: ah_local_db::HOSTED_CHAT_INSTALL_RESOLVER_RESULT,
            search_path: ah_local_db::HOSTED_CHAT_INSTALL_RESOLVER_SEARCH_PATH,
            body: ah_local_db::HOSTED_GITLAB_INSTALL_RESOLVER_BODY,
            language: "sql",
            volatility: "STABLE",
        },
    )
    .await
}

/// Converge the hosted resource-ledger clearing function
/// [`ah_local_db::HOSTED_ORG_RESOURCE_LEDGER_CLEAR_FUNCTION`] and the owner
/// authority it reads and deletes through.
///
/// The request role cannot delete a `resource_branches` row: the cascade into
/// `resource_intents` runs as the table owner, around the intents' row
/// security, and could remove another organization's or a NULL-owner intent
/// that hangs off the branch. Organization deletion must still clear the
/// organization's branches before its tenant row (neither `owner_org_id`
/// foreign key has an `ON DELETE` action), so it goes through this
/// SECURITY DEFINER function, whose owner (the NOLOGIN schema owner) gets:
///
/// * on `resource_branches`: SELECT and DELETE, plus UPDATE of `last_seen`
///   only, which `SELECT … FOR UPDATE` needs to lock the branches against a
///   concurrent intent. It reaches only the signed organization's rows,
///   through the PUBLIC tenant policy;
/// * on `resource_intents`: SELECT, and the SELECT-only
///   [`ah_local_db::HOSTED_ORG_RESOURCE_LEDGER_CLEAR_POLICY`], which shows it
///   every intent attached to one of the signed organization's own branches,
///   whoever owns it.
///
/// Both relations must already have converged in this transaction (their
/// helper drops every policy and revokes the complete ACL), so this runs after
/// them on every run. `schema`, `security_schema`, `owner`, `request`,
/// `intents_table` and `branches_table` must already be quoted identifiers
/// (the tables schema-qualified).
async fn converge_org_resource_ledger_clear(
    connection: &mut sqlx::PgConnection,
    schema: &str,
    security_schema: &str,
    owner: &str,
    request: &str,
    intents_table: &str,
    branches_table: &str,
) -> Result<(), sqlx::Error> {
    sqlx::raw_sql(&format!(
        "CREATE POLICY {policy} ON {intents_table} FOR SELECT TO {owner} USING ({using}); \
         GRANT SELECT ON TABLE {intents_table} TO {owner}; \
         GRANT SELECT, DELETE ON TABLE {branches_table} TO {owner}; \
         GRANT UPDATE (last_seen) ON TABLE {branches_table} TO {owner}",
        policy = ah_local_db::HOSTED_ORG_RESOURCE_LEDGER_CLEAR_POLICY,
        using = ah_local_db::hosted_org_resource_ledger_clear_policy_using(security_schema),
    ))
    .execute(&mut *connection)
    .await?;
    let body = ah_local_db::hosted_org_resource_ledger_clear_body(security_schema);
    converge_request_definer(
        connection,
        schema,
        owner,
        request,
        &RequestDefiner {
            name: ah_local_db::HOSTED_ORG_RESOURCE_LEDGER_CLEAR_FUNCTION,
            parameters: ah_local_db::HOSTED_ORG_RESOURCE_LEDGER_CLEAR_ARGUMENTS,
            argument_types: ah_local_db::HOSTED_ORG_RESOURCE_LEDGER_CLEAR_ARGUMENT_TYPES,
            result: ah_local_db::HOSTED_ORG_RESOURCE_LEDGER_CLEAR_RESULT,
            search_path: ah_local_db::HOSTED_ORG_RESOURCE_LEDGER_CLEAR_SEARCH_PATH,
            body: &body,
            language: "plpgsql",
            volatility: "VOLATILE",
        },
    )
    .await
}

/// Converge the hosted executor-gateway control plane
/// (Durable-Execution-State-and-HA.md §4, axis 2) onto the dedicated gateway
/// login `gateway` (already converged by [`product_login_role_sql`]):
///
/// * `server_nodes`, the replica registry, and `executor_gateways`, the
///   connection-ownership relation. `server_nodes` has no tenant column:
///   its complete ACL is replaced by the gateway's
///   [`SERVER_NODES_GATEWAY_PRIVILEGES`]. `executor_gateways` is keyed by the
///   organization the connection's SVID authorizes (`org_id`), so it takes
///   the forced tenant floor keyed on that column
///   ([`converge_forced_tenant_isolation`]) and maintenance's gated SELECT,
///   plus the gateway's `ALL USING (true)` policy with
///   [`EXECUTOR_GATEWAYS_GATEWAY_PRIVILEGES`] and the schema owner's
///   SELECT-only one. The request role keeps nothing on either relation (the
///   platform migration re-grants it DML on every table before this pass
///   revokes it), so it serves no request traffic; the schema owner reads the
///   leases only as the owner of the presence resolver.
/// * `issued_svids`, the enrollment record: the forced tenant floor keyed on
///   its text `tenant` column (`tenant = current_org_id()`, the signed org in
///   canonical lowercase UUID form), the request role limited to
///   [`ISSUED_SVIDS_REQUEST_PRIVILEGES`] plus `UPDATE (revoked_at)`, and the
///   gateway's SELECT-only
///   [`ah_local_db::HOSTED_ISSUED_SVIDS_GATEWAY_POLICY`] for its by-serial
///   lookups of the SVID a connection presents, before any organization is
///   known.
/// * `commands`: the platform owns the relation's tenant and worker policies;
///   convergence owns only the gateway's
///   [`ah_local_db::HOSTED_COMMANDS_GATEWAY_POLICY`] and privileges
///   ([`COMMANDS_GATEWAY_PRIVILEGES`] plus UPDATE of the claim/result columns
///   [`ah_local_db::HOSTED_COMMANDS_GATEWAY_UPDATE_COLUMNS`] only), so it can
///   neither enqueue a command nor retarget one's executor, organization,
///   fencing tuple, verb or payload.
/// * `executor_credential_grants`, the sealed single-use credential grants
///   of credentialed commands: the forced tenant floor keyed on `org_id`,
///   maintenance's gated SELECT, the gateway's
///   [`ah_local_db::HOSTED_CREDENTIAL_GRANTS_GATEWAY_POLICY`] with
///   [`CREDENTIAL_GRANTS_GATEWAY_PRIVILEGES`] plus UPDATE of the burn columns
///   [`ah_local_db::HOSTED_CREDENTIAL_GRANTS_GATEWAY_UPDATE_COLUMNS`] only, and
///   the product background login's
///   [`ah_local_db::HOSTED_CREDENTIAL_GRANTS_DELIVERY_POLICY`] with
///   [`CREDENTIAL_GRANTS_DELIVERY_PRIVILEGES`]. The request role and the
///   platform worker hold nothing. The gateway's statement names the
///   organization and executor of the connection's validated SVID.
/// * the presence resolver
///   [`ah_local_db::HOSTED_EXECUTOR_GATEWAY_PRESENCE_FUNCTION`], through
///   which a signed request reads its own organization's gateway rows.
/// * the session-placement predicate
///   [`ah_local_db::HOSTED_GATEWAY_SESSION_PLACEMENT_FUNCTION`], executable
///   by the gateway alone, through which it learns whether a session is live
///   on the executor asking for its recording-upload token. Its owner reads
///   the platform-registered `hosted_executor_assignments` through the
///   owner-only [`ah_local_db::HOSTED_GATEWAY_SESSION_PLACEMENT_POLICY`],
///   which this convergence owns beside the platform's policies there; the
///   gateway holds nothing on that relation.
/// * the compute-order definers
///   [`ah_local_db::HOSTED_COMPUTE_ORDERS_FOR_ENROLLMENT_FUNCTION`] and
///   [`ah_local_db::HOSTED_COMPUTE_ORDER_RECORD_ENROLLMENT_FUNCTION`],
///   executable by the gateway alone, through which it lists an
///   organization's approved compute orders and records on one of them a
///   machine that enrolled after the approval (AQ8, FBAL-AREQ9). Their owner
///   reads `login_requests` through the owner-only
///   [`ah_local_db::HOSTED_COMPUTE_ORDER_OWNER_READ_POLICY`] and writes the
///   `approval` column alone through
///   [`ah_local_db::HOSTED_COMPUTE_ORDER_OWNER_UPDATE_POLICY`]; the gateway
///   holds nothing on that relation.
///
/// Every gateway policy is `USING (true)` (and `WITH CHECK (true)` where it
/// applies to writes), and must stay constant. The gateway is deliberately
/// not a member of the platform worker, so it holds no EXECUTE on the
/// platform's `current_org_id()` (whose EXECUTE ACL the platform audits as
/// exactly the request, worker and maintenance roles). PostgreSQL ORs the
/// permissive policies that apply to the querying role; the PUBLIC
/// `ah_tenant_isolation` policy always applies, and the planner folds
/// `tenant_predicate OR true` to `true` before execution, so its
/// `current_org_id()` call is never initialised for the gateway. A
/// non-constant gateway policy would leave the call in the plan and fail every
/// gateway statement with "permission denied for function current_org_id".
///
/// `schema`, `security_schema`, `owner`, `request`, `maintenance`,
/// `delivery_worker` and `gateway` must already be quoted identifiers.
#[allow(clippy::too_many_arguments)]
async fn converge_executor_gateway_control_plane(
    connection: &mut sqlx::PgConnection,
    schema: &str,
    security_schema: &str,
    owner: &str,
    request: &str,
    maintenance: &str,
    delivery_worker: &str,
    gateway: &str,
) -> Result<(), sqlx::Error> {
    use ah_local_db::{
        HOSTED_COMMANDS_GATEWAY_POLICY, HOSTED_COMMANDS_GATEWAY_UPDATE_COLUMNS,
        HOSTED_EXECUTOR_GATEWAY_POLICY, HOSTED_EXECUTOR_GATEWAY_PRESENCE_POLICY,
        HOSTED_ISSUED_SVIDS_GATEWAY_POLICY,
    };

    // The gateway reaches the product relations directly. The data schema
    // grants USAGE to PUBLIC by default, but the gateway has no parent role
    // to inherit it from if an operator hardens that default away.
    sqlx::query(&format!("GRANT USAGE ON SCHEMA {schema} TO {gateway}"))
        .execute(&mut *connection)
        .await?;

    let server_nodes = format!("{schema}.\"server_nodes\"");
    revoke_complete_relation_acl(connection, &server_nodes).await?;
    sqlx::query(&format!(
        "GRANT {SERVER_NODES_GATEWAY_PRIVILEGES} ON TABLE {server_nodes} TO {gateway}"
    ))
    .execute(&mut *connection)
    .await?;

    let gateways = format!("{schema}.\"executor_gateways\"");
    converge_forced_tenant_isolation(
        connection,
        &gateways,
        "org_id",
        security_schema,
        maintenance,
    )
    .await?;
    sqlx::raw_sql(&format!(
        "CREATE POLICY {HOSTED_EXECUTOR_GATEWAY_POLICY} ON {gateways} TO {gateway} \
           USING (true) WITH CHECK (true); \
         CREATE POLICY {HOSTED_EXECUTOR_GATEWAY_PRESENCE_POLICY} ON {gateways} \
           FOR SELECT TO {owner} USING (true); \
         GRANT {EXECUTOR_GATEWAYS_GATEWAY_PRIVILEGES} ON TABLE {gateways} TO {gateway}; \
         GRANT SELECT ON TABLE {gateways} TO {maintenance}; \
         GRANT SELECT ON TABLE {gateways} TO {owner}"
    ))
    .execute(&mut *connection)
    .await?;

    let issued_svids = format!("{schema}.\"issued_svids\"");
    converge_forced_tenant_isolation(
        connection,
        &issued_svids,
        "tenant",
        security_schema,
        maintenance,
    )
    .await?;
    sqlx::raw_sql(&format!(
        "CREATE POLICY {HOSTED_ISSUED_SVIDS_GATEWAY_POLICY} ON {issued_svids} \
           FOR SELECT TO {gateway} USING (true); \
         GRANT {ISSUED_SVIDS_REQUEST_PRIVILEGES} ON TABLE {issued_svids} TO {request}; \
         GRANT {ISSUED_SVIDS_REQUEST_COLUMN_PRIVILEGES} ON TABLE {issued_svids} TO {request}; \
         GRANT SELECT ON TABLE {issued_svids} TO {maintenance}; \
         GRANT {ISSUED_SVIDS_GATEWAY_PRIVILEGES} ON TABLE {issued_svids} TO {gateway}; \
         GRANT SELECT ON TABLE {issued_svids} TO {owner}"
    ))
    .execute(&mut *connection)
    .await?;

    let commands = format!("{schema}.\"commands\"");
    let update_columns = HOSTED_COMMANDS_GATEWAY_UPDATE_COLUMNS.join(", ");
    sqlx::raw_sql(&format!(
        "DROP POLICY IF EXISTS {HOSTED_COMMANDS_GATEWAY_POLICY} ON {commands}; \
         REVOKE ALL ON TABLE {commands} FROM {gateway}; \
         CREATE POLICY {HOSTED_COMMANDS_GATEWAY_POLICY} ON {commands} TO {gateway} \
           USING (true) WITH CHECK (true); \
         GRANT {COMMANDS_GATEWAY_PRIVILEGES} ON TABLE {commands} TO {gateway}; \
         GRANT UPDATE ({update_columns}) ON TABLE {commands} TO {gateway}"
    ))
    .execute(&mut *connection)
    .await?;

    let credential_grants = format!("{schema}.\"executor_credential_grants\"");
    converge_forced_tenant_isolation(
        connection,
        &credential_grants,
        "org_id",
        security_schema,
        maintenance,
    )
    .await?;
    let burn_columns = ah_local_db::HOSTED_CREDENTIAL_GRANTS_GATEWAY_UPDATE_COLUMNS.join(", ");
    sqlx::raw_sql(&format!(
        "CREATE POLICY {gateway_policy} ON {credential_grants} TO {gateway} \
           USING (true) WITH CHECK (true); \
         CREATE POLICY {delivery_policy} ON {credential_grants} TO {delivery_worker} \
           USING (true) WITH CHECK (true); \
         GRANT {CREDENTIAL_GRANTS_GATEWAY_PRIVILEGES} ON TABLE {credential_grants} \
           TO {gateway}; \
         GRANT UPDATE ({burn_columns}) ON TABLE {credential_grants} TO {gateway}; \
         GRANT {CREDENTIAL_GRANTS_DELIVERY_PRIVILEGES} ON TABLE {credential_grants} \
           TO {delivery_worker}; \
         GRANT SELECT ON TABLE {credential_grants} TO {maintenance}",
        gateway_policy = ah_local_db::HOSTED_CREDENTIAL_GRANTS_GATEWAY_POLICY,
        delivery_policy = ah_local_db::HOSTED_CREDENTIAL_GRANTS_DELIVERY_POLICY,
    ))
    .execute(&mut *connection)
    .await?;

    let body = ah_local_db::hosted_executor_gateway_presence_body(security_schema);
    converge_request_definer(
        connection,
        schema,
        owner,
        request,
        &RequestDefiner {
            name: ah_local_db::HOSTED_EXECUTOR_GATEWAY_PRESENCE_FUNCTION,
            parameters: "",
            argument_types: "",
            result: ah_local_db::HOSTED_EXECUTOR_GATEWAY_PRESENCE_RESULT,
            search_path: ah_local_db::HOSTED_EXECUTOR_GATEWAY_PRESENCE_SEARCH_PATH,
            body: &body,
            language: "sql",
            volatility: "STABLE",
        },
    )
    .await?;

    // The gateway's session-placement predicate (recording-upload tokens):
    // its owner reads `hosted_executor_assignments`, a platform-registered
    // relation, through an owner-only SELECT policy of its own, which this
    // convergence owns; the gateway gets EXECUTE on the predicate and nothing
    // on the relation.
    let assignments = format!("{schema}.\"hosted_executor_assignments\"");
    sqlx::raw_sql(&format!(
        "DROP POLICY IF EXISTS {placement_policy} ON {assignments}; \
         CREATE POLICY {placement_policy} ON {assignments} \
           FOR SELECT TO {owner} USING (true); \
         GRANT SELECT ON TABLE {assignments} TO {owner}",
        placement_policy = ah_local_db::HOSTED_GATEWAY_SESSION_PLACEMENT_POLICY,
    ))
    .execute(&mut *connection)
    .await?;
    converge_request_definer(
        connection,
        schema,
        owner,
        gateway,
        &RequestDefiner {
            name: ah_local_db::HOSTED_GATEWAY_SESSION_PLACEMENT_FUNCTION,
            parameters: ah_local_db::HOSTED_GATEWAY_SESSION_PLACEMENT_ARGUMENTS,
            argument_types: ah_local_db::HOSTED_GATEWAY_SESSION_PLACEMENT_ARGUMENT_TYPES,
            result: ah_local_db::HOSTED_GATEWAY_SESSION_PLACEMENT_RESULT,
            search_path: ah_local_db::HOSTED_GATEWAY_SESSION_PLACEMENT_SEARCH_PATH,
            body: ah_local_db::HOSTED_GATEWAY_SESSION_PLACEMENT_BODY,
            language: "sql",
            volatility: "STABLE",
        },
    )
    .await?;

    // The gateway's compute-order definers (AQ8, FBAL-AREQ9: an order is
    // verified when a machine it bought enrolls). `login_requests` is a
    // signed-request tenant relation, converged above with the request role's
    // privileges only; its owner-only SELECT and UPDATE policies and the
    // owner's SELECT and UPDATE of `approval` are added here, after that
    // convergence dropped every policy and revoked the complete ACL. The
    // gateway gets EXECUTE on the two definers and nothing on the relation.
    let login_requests = format!("{schema}.\"login_requests\"");
    sqlx::raw_sql(&format!(
        "DROP POLICY IF EXISTS {read_policy} ON {login_requests}; \
         DROP POLICY IF EXISTS {update_policy} ON {login_requests}; \
         CREATE POLICY {read_policy} ON {login_requests} \
           FOR SELECT TO {owner} USING (true); \
         CREATE POLICY {update_policy} ON {login_requests} \
           FOR UPDATE TO {owner} USING (true) WITH CHECK (true); \
         GRANT SELECT ON TABLE {login_requests} TO {owner}; \
         GRANT UPDATE (approval) ON TABLE {login_requests} TO {owner}",
        read_policy = ah_local_db::HOSTED_COMPUTE_ORDER_OWNER_READ_POLICY,
        update_policy = ah_local_db::HOSTED_COMPUTE_ORDER_OWNER_UPDATE_POLICY,
    ))
    .execute(&mut *connection)
    .await?;
    converge_request_definer(
        connection,
        schema,
        owner,
        gateway,
        &RequestDefiner {
            name: ah_local_db::HOSTED_COMPUTE_ORDERS_FOR_ENROLLMENT_FUNCTION,
            parameters: ah_local_db::HOSTED_COMPUTE_ORDERS_FOR_ENROLLMENT_ARGUMENTS,
            argument_types: ah_local_db::HOSTED_COMPUTE_ORDERS_FOR_ENROLLMENT_ARGUMENT_TYPES,
            result: ah_local_db::HOSTED_COMPUTE_ORDERS_FOR_ENROLLMENT_RESULT,
            search_path: ah_local_db::HOSTED_COMPUTE_ORDER_DEFINER_SEARCH_PATH,
            body: ah_local_db::HOSTED_COMPUTE_ORDERS_FOR_ENROLLMENT_BODY,
            language: "sql",
            volatility: "STABLE",
        },
    )
    .await?;
    converge_request_definer(
        connection,
        schema,
        owner,
        gateway,
        &RequestDefiner {
            name: ah_local_db::HOSTED_COMPUTE_ORDER_RECORD_ENROLLMENT_FUNCTION,
            parameters: ah_local_db::HOSTED_COMPUTE_ORDER_RECORD_ENROLLMENT_ARGUMENTS,
            argument_types: ah_local_db::HOSTED_COMPUTE_ORDER_RECORD_ENROLLMENT_ARGUMENT_TYPES,
            result: ah_local_db::HOSTED_COMPUTE_ORDER_RECORD_ENROLLMENT_RESULT,
            search_path: ah_local_db::HOSTED_COMPUTE_ORDER_DEFINER_SEARCH_PATH,
            body: ah_local_db::HOSTED_COMPUTE_ORDER_RECORD_ENROLLMENT_BODY,
            language: "plpgsql",
            volatility: "VOLATILE",
        },
    )
    .await
}

async fn converge_session_delivery_policy(
    migration_database_url: &str,
    names: &PgNames,
    require_platform_prerequisites: bool,
) -> Result<(), MigrationError> {
    // Product migrations are embedded against the product `public` schema.
    // Test fixtures may place the platform catalog in a suffixed schema, but
    // that must not redirect product policy convergence away from its table.
    // Identifier derivation. These errors name a rejected role/schema
    // identifier, never a credential, so the phase label plus the rejection
    // reason is exactly what an operator needs.
    const IDENTIFIERS: &str = "policy_identifier_derivation";
    let schema =
        quote_ident("public").map_err(|error| platform_migration_failure(IDENTIFIERS, error))?;
    let security_schema = quote_ident(&names.sec_schema)
        .map_err(|error| platform_migration_failure(IDENTIFIERS, error))?;
    let owner = quote_ident(&names.owner)
        .map_err(|error| platform_migration_failure(IDENTIFIERS, error))?;
    let request = quote_ident(&names.request)
        .map_err(|error| platform_migration_failure(IDENTIFIERS, error))?;
    let worker = quote_ident(&names.worker)
        .map_err(|error| platform_migration_failure(IDENTIFIERS, error))?;
    let delivery_worker_name = ah_local_db::hosted_session_delivery_worker_role(&names.worker)
        .map_err(|error| platform_migration_failure(IDENTIFIERS, error))?;
    let delivery_worker = quote_ident(&delivery_worker_name)
        .map_err(|error| platform_migration_failure(IDENTIFIERS, error))?;
    let gateway_name = ah_local_db::hosted_executor_gateway_role(&names.worker)
        .map_err(|error| platform_migration_failure(IDENTIFIERS, error))?;
    let gateway = quote_ident(&gateway_name)
        .map_err(|error| platform_migration_failure(IDENTIFIERS, error))?;
    let maintenance = quote_ident(&names.maintenance)
        .map_err(|error| platform_migration_failure(IDENTIFIERS, error))?;
    let badge_name = ah_local_db::hosted_badge_service_role(&names.request)
        .map_err(|error| platform_migration_failure(IDENTIFIERS, error))?;
    let badge =
        quote_ident(&badge_name).map_err(|error| platform_migration_failure(IDENTIFIERS, error))?;
    let table = format!("{schema}.\"session_delivery_operations\"");

    let connect_options = PgConnectOptions::from_str(migration_database_url)
        .map_err(|_| MigrationError::InvalidMigrationCredential)?
        .application_name(PRODUCT_POLICY_APPLICATION_NAME)
        .disable_statement_logging();
    let pool = PgPoolOptions::new()
        .min_connections(1)
        .max_connections(1)
        .connect_with(connect_options)
        .await
        .map_err(|_| MigrationError::ProductConnection)?;

    let operation = async {
        let mut connection = pool
            .acquire()
            .await
            .map_err(|error| platform_migration_failure("policy_pool_acquire", error))?;
        sqlx::migrate::Migrate::lock(&mut *connection)
            .await
            .map_err(|error| platform_migration_failure("policy_migration_lock", error))?;
        let policy_result = async {
            let relation: Option<(bool, bool)> = sqlx::query_as(
                "SELECT TRUE, EXISTS (\
                     SELECT 1 FROM pg_catalog.pg_attribute attribute \
                     WHERE attribute.attrelid = relation.oid \
                       AND attribute.attname = 'org_id' \
                       AND attribute.attnum > 0 AND NOT attribute.attisdropped) \
                 FROM pg_catalog.pg_class relation \
                 JOIN pg_catalog.pg_namespace namespace ON namespace.oid = relation.relnamespace \
                 WHERE namespace.nspname = $1 \
                   AND relation.relname = 'session_delivery_operations' \
                   AND relation.relkind IN ('r', 'p')",
            )
            .bind("public")
            .fetch_optional(&mut *connection)
            .await
            .map_err(|error| platform_migration_failure("policy_relation_probe", error))?;
            let Some((_exists, has_org_id)) = relation else {
                return Ok(());
            };
            if !has_org_id {
                return Err(platform_migration_violation(
                    "policy_relation_probe",
                    "public.session_delivery_operations exists without an org_id column",
                ));
            }

            let platform_prerequisites: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM pg_catalog.pg_roles WHERE rolname = $1) \
                     AND EXISTS (SELECT 1 FROM pg_catalog.pg_roles WHERE rolname = $2) \
                     AND EXISTS (SELECT 1 FROM pg_catalog.pg_roles WHERE rolname = $3) \
                     AND EXISTS (SELECT 1 FROM pg_catalog.pg_roles WHERE rolname = $4) \
                     AND EXISTS ( \
                       SELECT 1 FROM pg_catalog.pg_proc routine \
                       JOIN pg_catalog.pg_namespace namespace \
                         ON namespace.oid = routine.pronamespace \
                       WHERE namespace.nspname = $5 \
                         AND routine.proname = 'current_org_id' \
                         AND routine.pronargs = 0)",
            )
            .bind(&names.owner)
            .bind(&names.request)
            .bind(&names.worker)
            .bind(&names.maintenance)
            .bind(&names.sec_schema)
            .fetch_one(&mut *connection)
            .await
            .map_err(|error| platform_migration_failure("policy_prerequisite_probe", error))?;
            if !platform_prerequisites {
                return if require_platform_prerequisites {
                    Err(platform_migration_violation(
                        "policy_prerequisite_probe",
                        "a platform role or the signed org-context function is absent after \
                         the authoritative platform migration",
                    ))
                } else {
                    Ok(())
                };
            }

            let mut transaction = connection
                .begin()
                .await
                .map_err(|error| platform_migration_failure("policy_transaction_begin", error))?;
            let result = async {
                // The platform worker's relation registry is deliberately
                // exact. Keep this newer product-owned journal on a dedicated
                // role which inherits the platform worker's already-audited
                // capabilities, but never gives the platform role authority on
                // a relation absent from its pinned registry.
                sqlx::raw_sql(&product_login_role_sql(
                    &delivery_worker_name,
                    &delivery_worker,
                    "session delivery worker",
                    Some(&worker),
                ))
                .execute(transaction.as_mut())
                .await?;
                // The executor gateway's own login (Durable-Execution-State-and-HA.md
                // §4: a separate deployment pool with its own connection
                // budget). It has no parent role at all: the platform worker's
                // cross-organization authority (sessions, tasks, channel
                // secrets, tenant data keys, ...) is exactly what the most
                // network-exposed process must not hold. Its privileges are
                // converged below by `converge_executor_gateway_control_plane`.
                sqlx::raw_sql(&product_login_role_sql(
                    &gateway_name,
                    &gateway,
                    "executor gateway",
                    None,
                ))
                .execute(transaction.as_mut())
                .await?;
                // The badge service role (class B): NOLOGIN, assumed by the
                // request login only through an explicit SET ROLE. Its
                // privileges are converged below by `converge_badge_service`.
                sqlx::raw_sql(&badge_service_role_sql(&badge_name, &badge, &request))
                    .execute(transaction.as_mut())
                    .await?;

                // PostgreSQL policy expressions require schema USAGE when they
                // are parsed. The platform deliberately revoked it from the
                // migration login, so grant it transactionally via the NOLOGIN
                // owner and revoke it before commit. See PostgreSQL RLS:
                // https://www.postgresql.org/docs/current/ddl-rowsecurity.html
                sqlx::query(&format!("SET LOCAL ROLE {owner}"))
                    .execute(transaction.as_mut())
                    .await?;
                sqlx::query(&format!(
                    "GRANT USAGE ON SCHEMA {security_schema} TO SESSION_USER"
                ))
                .execute(transaction.as_mut())
                .await?;
                sqlx::query("RESET ROLE").execute(transaction.as_mut()).await?;

                converge_forced_tenant_isolation(
                    transaction.as_mut(),
                    &table,
                    "org_id",
                    &security_schema,
                    &maintenance,
                )
                .await?;
                // Request traffic creates operations; the background worker
                // only claims and advances existing operations. Neither
                // principal has a runtime reason to delete journal evidence,
                // and the worker must not be able to invent operations.
                sqlx::query(&format!(
                    "CREATE POLICY ah_worker_cross_org ON {table} TO {delivery_worker} \
                     USING (true) WITH CHECK (true)"
                ))
                .execute(transaction.as_mut())
                .await?;
                sqlx::raw_sql(&format!(
                    "GRANT {SESSION_DELIVERY_OPERATIONS_REQUEST_PRIVILEGES} ON TABLE {table} \
                       TO {request}; \
                     GRANT {SESSION_DELIVERY_OPERATIONS_DELIVERY_PRIVILEGES} ON TABLE {table} \
                       TO {delivery_worker}"
                ))
                .execute(transaction.as_mut())
                .await?;
                sqlx::query(&format!("GRANT SELECT ON TABLE {table} TO {maintenance}"))
                    .execute(transaction.as_mut())
                    .await?;

                // A crash after acknowledgement may leave source completion
                // for the periodic worker. Product convergence owns the full
                // forced-RLS and ACL posture of these two source relations too:
                // request traffic stays tenant-scoped, maintenance stays
                // read-only and gated, and the delivery worker receives only
                // the SELECT+UPDATE needed for post-ack finalization.
                for source_table in SESSION_DELIVERY_SOURCE_TABLES {
                    let source_table = format!("{schema}.\"{source_table}\"");
                    converge_forced_tenant_isolation(
                        transaction.as_mut(),
                        &source_table,
                        "org_id",
                        &security_schema,
                        &maintenance,
                    )
                    .await?;
                    sqlx::query(&format!(
                        "CREATE POLICY ah_session_delivery_worker ON {source_table} \
                         TO {delivery_worker} USING (true) WITH CHECK (true)"
                    ))
                    .execute(transaction.as_mut())
                    .await?;
                    sqlx::raw_sql(&format!(
                        "GRANT {SESSION_DELIVERY_SOURCE_REQUEST_PRIVILEGES} \
                           ON TABLE {source_table} TO {request}; \
                         GRANT {SESSION_DELIVERY_SOURCE_DELIVERY_PRIVILEGES} \
                           ON TABLE {source_table} TO {delivery_worker}; \
                         GRANT SELECT ON TABLE {source_table} TO {maintenance}"
                    ))
                    .execute(transaction.as_mut())
                    .await?;
                }

                // Task operations: request traffic owns them in signed org
                // transactions — the progress driver's writes included; on the
                // background login the orphan sweep reads operations past
                // `pending` and the progress driver's scan lists unsettled
                // ones, SELECT only, each through one named policy. See
                // `TASK_OPERATIONS_REQUEST_PRIVILEGES`.
                let task_operations = format!("{schema}.\"task_operations\"");
                converge_forced_tenant_isolation(
                    transaction.as_mut(),
                    &task_operations,
                    "org_id",
                    &security_schema,
                    &maintenance,
                )
                .await?;
                sqlx::raw_sql(&format!(
                    "CREATE POLICY {sweep_policy} ON {task_operations} \
                       FOR SELECT TO {delivery_worker} USING ({sweep_predicate}); \
                     CREATE POLICY {progress_policy} ON {task_operations} \
                       FOR SELECT TO {delivery_worker} USING ({progress_predicate}); \
                     GRANT {TASK_OPERATIONS_REQUEST_PRIVILEGES} ON TABLE {task_operations} \
                       TO {request}; \
                     GRANT SELECT ({background_columns}) ON TABLE {task_operations} \
                       TO {delivery_worker}; \
                     GRANT SELECT ON TABLE {task_operations} TO {maintenance}",
                    background_columns =
                        ah_local_db::HOSTED_BACKGROUND_OPERATION_COLUMNS.join(", "),
                    sweep_policy = ah_local_db::HOSTED_SWEEP_POLICY,
                    sweep_predicate = ah_local_db::HOSTED_SWEEP_POLICY_PREDICATE,
                    progress_policy = ah_local_db::HOSTED_PROGRESS_POLICY,
                    progress_predicate = ah_local_db::HOSTED_PROGRESS_POLICY_PREDICATE,
                ))
                .execute(transaction.as_mut())
                .await?;

                // Wait events: request traffic owns them in signed org
                // transactions — the progress driver's consumes included — and
                // no worker reaches them. See
                // `TASK_WAIT_EVENTS_REQUEST_PRIVILEGES`.
                let task_wait_events = format!("{schema}.\"task_wait_events\"");
                converge_forced_tenant_isolation(
                    transaction.as_mut(),
                    &task_wait_events,
                    "org_id",
                    &security_schema,
                    &maintenance,
                )
                .await?;
                sqlx::raw_sql(&format!(
                    "GRANT {TASK_WAIT_EVENTS_REQUEST_PRIVILEGES} ON TABLE {task_wait_events} \
                       TO {request}; \
                     GRANT SELECT ON TABLE {task_wait_events} TO {maintenance}"
                ))
                .execute(transaction.as_mut())
                .await?;

                // Workflow runs: request traffic owns them in signed org
                // transactions — the progress driver's run steps included —
                // and the background login only lists the runs with work left,
                // SELECT only, through one named policy and a column-level
                // grant. See `WORKFLOW_RUNS_REQUEST_PRIVILEGES`.
                let workflow_runs = format!("{schema}.\"workflow_runs\"");
                converge_forced_tenant_isolation(
                    transaction.as_mut(),
                    &workflow_runs,
                    "org_id",
                    &security_schema,
                    &maintenance,
                )
                .await?;
                sqlx::raw_sql(&format!(
                    "CREATE POLICY {run_policy} ON {workflow_runs} \
                       FOR SELECT TO {delivery_worker} USING ({run_predicate}); \
                     GRANT {WORKFLOW_RUNS_REQUEST_PRIVILEGES} ON TABLE {workflow_runs} \
                       TO {request}; \
                     GRANT SELECT ({run_columns}) ON TABLE {workflow_runs} \
                       TO {delivery_worker}; \
                     GRANT SELECT ON TABLE {workflow_runs} TO {maintenance}",
                    run_columns = ah_local_db::HOSTED_BACKGROUND_RUN_COLUMNS.join(", "),
                    run_policy = ah_local_db::HOSTED_RUN_PROGRESS_POLICY,
                    run_predicate = ah_local_db::HOSTED_RUN_PROGRESS_POLICY_PREDICATE,
                ))
                .execute(transaction.as_mut())
                .await?;

                // Node instances: written only with their run's step, in
                // signed org transactions; no worker reaches them. See
                // `WORKFLOW_NODE_INSTANCES_REQUEST_PRIVILEGES`.
                let node_instances = format!("{schema}.\"workflow_node_instances\"");
                converge_forced_tenant_isolation(
                    transaction.as_mut(),
                    &node_instances,
                    "org_id",
                    &security_schema,
                    &maintenance,
                )
                .await?;
                sqlx::raw_sql(&format!(
                    "GRANT {WORKFLOW_NODE_INSTANCES_REQUEST_PRIVILEGES} ON TABLE {node_instances} \
                       TO {request}; \
                     GRANT SELECT ON TABLE {node_instances} TO {maintenance}"
                ))
                .execute(transaction.as_mut())
                .await?;

                // The workspace event log: signed request traffic and the
                // product background login both append (the session
                // producer runs inside every `session_events` insert), and
                // nothing rewrites it. See
                // `WORKSPACE_FEED_EVENTS_REQUEST_PRIVILEGES`.
                let feed_events = format!("{schema}.\"workspace_feed_events\"");
                converge_forced_tenant_isolation(
                    transaction.as_mut(),
                    &feed_events,
                    "org_id",
                    &security_schema,
                    &maintenance,
                )
                .await?;
                sqlx::raw_sql(&format!(
                    "CREATE POLICY ah_session_delivery_worker ON {feed_events} \
                       TO {delivery_worker} USING (true) WITH CHECK (true); \
                     GRANT {WORKSPACE_FEED_EVENTS_REQUEST_PRIVILEGES} ON TABLE {feed_events} \
                       TO {request}; \
                     GRANT {WORKSPACE_FEED_EVENTS_DELIVERY_PRIVILEGES} ON TABLE {feed_events} \
                       TO {delivery_worker}; \
                     GRANT SELECT ON TABLE {feed_events} TO {maintenance}"
                ))
                .execute(transaction.as_mut())
                .await?;

                // The commit sweep's own state and the repository fetcher's
                // model: the background login only, through one
                // constant-`true` policy each. See
                // `WORKSPACE_FEED_SWEEP_PRIVILEGES` and
                // `REPOSITORY_FETCHER_PRIVILEGES`.
                for (sweep_table, sweep_privileges) in
                    WORKSPACE_FEED_SWEEP_PRIVILEGES.into_iter().chain(REPOSITORY_FETCHER_PRIVILEGES)
                {
                    let sweep_table = format!("{schema}.\"{sweep_table}\"");
                    converge_forced_tenant_isolation(
                        transaction.as_mut(),
                        &sweep_table,
                        "org_id",
                        &security_schema,
                        &maintenance,
                    )
                    .await?;
                    sqlx::raw_sql(&format!(
                        "CREATE POLICY ah_session_delivery_worker ON {sweep_table} \
                           TO {delivery_worker} USING (true) WITH CHECK (true); \
                         GRANT {sweep_privileges} ON TABLE {sweep_table} TO {delivery_worker}; \
                         GRANT SELECT ON TABLE {sweep_table} TO {maintenance}"
                    ))
                    .execute(transaction.as_mut())
                    .await?;
                }

                // Suggestion approval audit is part of the acknowledged
                // operation's atomic finalization. `audit_events` predates the
                // platform optional-table registry, so product convergence
                // owns its complete forced-RLS posture: signed tenant requests,
                // gated read-only maintenance, and one write-only cross-org
                // policy for the dedicated delivery login.
                let audit_table = format!("{schema}.\"audit_events\"");
                converge_forced_tenant_isolation(
                    transaction.as_mut(),
                    &audit_table,
                    "org_id",
                    &security_schema,
                    &maintenance,
                )
                .await?;
                sqlx::raw_sql(&format!(
                    "CREATE POLICY ah_session_delivery_worker ON {audit_table} \
                       FOR INSERT TO {delivery_worker} WITH CHECK (true); \
                     GRANT {AUDIT_EVENTS_REQUEST_PRIVILEGES} ON TABLE {audit_table} TO {request}; \
                     GRANT SELECT ON TABLE {audit_table} TO {maintenance}; \
                     GRANT {AUDIT_EVENTS_DELIVERY_PRIVILEGES} ON TABLE {audit_table} \
                       TO {delivery_worker}; \
                     DO $ah_delivery_audit_sequence$ \
                     DECLARE sequence_name text; \
                             grantee_role name; \
                     BEGIN \
                       sequence_name := pg_catalog.pg_get_serial_sequence( \
                         '{audit_table}', 'id'); \
                       IF sequence_name IS NULL THEN \
                         RAISE EXCEPTION 'audit_events.id has no owned sequence'; \
                       END IF; \
                       EXECUTE pg_catalog.format( \
                         'REVOKE ALL ON SEQUENCE %s FROM PUBLIC', sequence_name); \
                       FOR grantee_role IN \
                         SELECT DISTINCT role.rolname \
                         FROM pg_catalog.pg_class sequence \
                         CROSS JOIN LATERAL aclexplode(COALESCE( \
                           sequence.relacl, acldefault('S', sequence.relowner))) privilege \
                         JOIN pg_catalog.pg_roles role ON role.oid = privilege.grantee \
                         WHERE sequence.oid = sequence_name::regclass \
                           AND privilege.grantee <> sequence.relowner \
                       LOOP \
                         EXECUTE pg_catalog.format( \
                           'REVOKE ALL ON SEQUENCE %s FROM %I', \
                           sequence_name, grantee_role); \
                       END LOOP; \
                       EXECUTE pg_catalog.format( \
                         'GRANT USAGE, SELECT ON SEQUENCE %s TO {request}', sequence_name); \
                       EXECUTE pg_catalog.format( \
                         'GRANT USAGE ON SEQUENCE %s TO {delivery_worker}', sequence_name); \
                     END $ah_delivery_audit_sequence$"
                ))
                .execute(transaction.as_mut())
                .await?;

                // Session-supervision ledgers take the same forced tenant
                // floor with request-only runtime authority. Maintenance keeps
                // its gated SELECT; no worker principal has a consumer.
                for ledger_table in SESSION_SUPERVISION_LEDGER_TABLES {
                    let ledger_table = format!("{schema}.\"{ledger_table}\"");
                    converge_forced_tenant_isolation(
                        transaction.as_mut(),
                        &ledger_table,
                        "org_id",
                        &security_schema,
                        &maintenance,
                    )
                    .await?;
                    sqlx::raw_sql(&format!(
                        "GRANT {SESSION_SUPERVISION_LEDGER_REQUEST_PRIVILEGES} \
                           ON TABLE {ledger_table} TO {request}; \
                         GRANT SELECT ON TABLE {ledger_table} TO {maintenance}"
                    ))
                    .execute(transaction.as_mut())
                    .await?;
                }

                // Genesis tenant tables whose only hosted accessors already run
                // inside the signed tenant transaction take the same forced
                // floor with request-only runtime authority.
                for (relation, request_privileges) in REQUEST_SIGNED_TENANT_TABLES {
                    let tenant_table = format!("{schema}.\"{relation}\"");
                    converge_forced_tenant_isolation(
                        transaction.as_mut(),
                        &tenant_table,
                        "org_id",
                        &security_schema,
                        &maintenance,
                    )
                    .await?;
                    sqlx::raw_sql(&format!(
                        "GRANT {request_privileges} ON TABLE {tenant_table} TO {request}; \
                         GRANT SELECT ON TABLE {tenant_table} TO {maintenance}"
                    ))
                    .execute(transaction.as_mut())
                    .await?;
                    // A member's history (FSA12): only the member the
                    // request is signed for reaches it, inside the tenant
                    // the floor admits, and on `conversations` the
                    // tenant's coding sessions too.
                    if ah_local_db::is_hosted_history_owner_relation(relation) {
                        converge_history_owner_policy(
                            transaction.as_mut(),
                            relation,
                            &tenant_table,
                            &security_schema,
                            &request,
                        )
                        .await?;
                    }
                }
                // Nothing inserts into `events`, so no principal needs its id
                // sequence. Own that ACL too, or the platform's schema-wide
                // request USAGE/SELECT on every sequence would survive.
                converge_owned_sequence_acl(
                    transaction.as_mut(),
                    &format!("{schema}.\"events\""),
                    "id",
                    None,
                )
                .await?;
                // `LoginRequestStore::create` draws each id from the owned
                // `login_requests_id_seq`, so the request role keeps exactly
                // the USAGE/SELECT the platform's schema-wide pass gives it.
                // Every other grantee (stale, PUBLIC, worker) is stripped.
                converge_owned_sequence_acl(
                    transaction.as_mut(),
                    &format!("{schema}.\"login_requests\""),
                    "id",
                    Some(("USAGE, SELECT", request.as_str())),
                )
                .await?;
                // `FsSnapshotStore::insert` draws each id from the owned
                // `fs_snapshots_id_seq` through the column default, and
                // nextval needs only USAGE; nothing hosted reads currval or
                // lastval. The request role keeps exactly USAGE, and every
                // other grantee (stale, PUBLIC, worker) is stripped.
                converge_owned_sequence_acl(
                    transaction.as_mut(),
                    &format!("{schema}.\"fs_snapshots\""),
                    "id",
                    Some(("USAGE", request.as_str())),
                )
                .await?;
                // `ChatOrgInstallStore::create` draws each id from the owned
                // `chat_org_installs_id_seq` through the column default
                // (nextval needs only USAGE) and reads the row back by its
                // key, never through currval or lastval. The request role
                // keeps exactly USAGE; every other grantee is stripped.
                converge_owned_sequence_acl(
                    transaction.as_mut(),
                    &format!("{schema}.\"chat_org_installs\""),
                    "id",
                    Some(("USAGE", request.as_str())),
                )
                .await?;
                // A forge webhook delivery names no organization, so it finds
                // its install through the two SECURITY DEFINER resolvers
                // (Hosted-Tenant-Isolation.md rule 4; operator decisions of
                // 2026-11-17 and 2026-11-18). Their NOLOGIN owner reads the
                // relation through one SELECT-only policy of its own, added
                // after the loop above dropped every policy and revoked the
                // complete ACL; the request role never matches it.
                let chat_org_installs_table = format!("{schema}.\"chat_org_installs\"");
                sqlx::raw_sql(&format!(
                    "GRANT SELECT ON TABLE {chat_org_installs_table} TO {owner}; \
                     CREATE POLICY {resolver_policy} ON {chat_org_installs_table} \
                       FOR SELECT TO {owner} USING (true)",
                    resolver_policy = ah_local_db::HOSTED_CHAT_INSTALL_RESOLVER_POLICY,
                ))
                .execute(transaction.as_mut())
                .await?;
                converge_chat_install_resolvers(transaction.as_mut(), &schema, &owner, &request)
                    .await?;

                // `resource_intents` is keyed by its nullable `owner_org_id`.
                // The hosted branch ledger signs every operation and always
                // writes the owner; NULL-owner (local or deployment-level)
                // rows match no signed org. No hosted reaper exists, so no
                // worker principal gets authority, and the text id has no
                // sequence.
                let resource_intents_table = format!("{schema}.\"resource_intents\"");
                let resource_branches_table = format!("{schema}.\"resource_branches\"");
                adopt_unowned_resource_branches(
                    transaction.as_mut(),
                    &resource_branches_table,
                    &resource_intents_table,
                )
                .await?;
                converge_forced_tenant_isolation(
                    transaction.as_mut(),
                    &resource_intents_table,
                    RESOURCE_INTENTS_TENANT_COLUMN,
                    &security_schema,
                    &maintenance,
                )
                .await?;
                sqlx::raw_sql(&format!(
                    "GRANT {RESOURCE_INTENTS_REQUEST_PRIVILEGES} ON TABLE {resource_intents_table} \
                       TO {request}; \
                     GRANT SELECT ON TABLE {resource_intents_table} TO {maintenance}"
                ))
                .execute(transaction.as_mut())
                .await?;

                // `resource_branches` (the ledger's ownership roots) is keyed
                // by its nullable `owner_org_id` the same way. The request
                // role may create and read its own org's branches and write
                // only `last_seen`; it can never delete one, so it cannot
                // cascade into another org's intents. The column grant comes
                // after the helper's complete (table and column) revoke, so
                // every run ends with exactly this ACL.
                converge_forced_tenant_isolation(
                    transaction.as_mut(),
                    &resource_branches_table,
                    RESOURCE_BRANCHES_TENANT_COLUMN,
                    &security_schema,
                    &maintenance,
                )
                .await?;
                sqlx::raw_sql(&format!(
                    "GRANT {RESOURCE_BRANCHES_REQUEST_PRIVILEGES} \
                       ON TABLE {resource_branches_table} TO {request}; \
                     GRANT {RESOURCE_BRANCHES_REQUEST_COLUMN_PRIVILEGES} \
                       ON TABLE {resource_branches_table} TO {request}; \
                     GRANT SELECT ON TABLE {resource_branches_table} TO {maintenance}"
                ))
                .execute(transaction.as_mut())
                .await?;
                // Organization deletion clears an organization's branches
                // (their intents go by cascade) only through the SECURITY
                // DEFINER clearing function, which proves the cascade removes
                // nothing but the organization's own terminated intents.
                converge_org_resource_ledger_clear(
                    transaction.as_mut(),
                    &schema,
                    &security_schema,
                    &owner,
                    &request,
                    &resource_intents_table,
                    &resource_branches_table,
                )
                .await?;

                // `workspaces` is read and moved between teams by the platform
                // team-management handlers, and created, registered, enrolled,
                // unenrolled and deleted by the product catalog API, all in the
                // owning org's signed transaction. The request role may read,
                // insert and delete its own org's rows and write only `team_id`
                // and the enrollment columns; the column grant comes after the
                // helper's complete (table and column) revoke, so every run
                // ends with exactly this ACL. An insert draws the id from the
                // owned sequence, so the request role holds exactly USAGE on
                // it (the platform's schema-wide request USAGE/SELECT is
                // revoked first).
                let workspaces_table = format!("{schema}.\"workspaces\"");
                converge_forced_tenant_isolation(
                    transaction.as_mut(),
                    &workspaces_table,
                    "org_id",
                    &security_schema,
                    &maintenance,
                )
                .await?;
                sqlx::raw_sql(&format!(
                    "GRANT {WORKSPACES_REQUEST_PRIVILEGES} ON TABLE {workspaces_table} \
                       TO {request}; \
                     GRANT {WORKSPACES_REQUEST_COLUMN_PRIVILEGES} \
                       ON TABLE {workspaces_table} TO {request}; \
                     GRANT SELECT ON TABLE {workspaces_table} TO {maintenance}; \
                     CREATE POLICY {sweep_policy} ON {workspaces_table} \
                       FOR SELECT TO {delivery_worker} USING ({sweep_using}); \
                     GRANT {WORKSPACES_DELIVERY_PRIVILEGES} ON TABLE {workspaces_table} \
                       TO {delivery_worker}",
                    sweep_policy = ah_local_db::HOSTED_WORKSPACE_FEED_SWEEP_POLICY,
                    sweep_using = ah_local_db::HOSTED_WORKSPACE_FEED_SWEEP_POLICY_USING,
                ))
                .execute(transaction.as_mut())
                .await?;
                converge_owned_sequence_acl(
                    transaction.as_mut(),
                    &workspaces_table,
                    "id",
                    Some(("USAGE", request.as_str())),
                )
                .await?;

                // The vault-sync relations, split by owner kind: the personal
                // relations under the forced user floor, the organization
                // relations under the forced tenant floor with owner policies,
                // each with exactly the request authority the signed
                // `ah-vault-sync` statements need.
                converge_vault_relations(
                    transaction.as_mut(),
                    &schema,
                    &security_schema,
                    &request,
                    &maintenance,
                )
                .await?;

                // The public telemetry badge relations (class B): only the
                // badge service role reaches them.
                converge_badge_service(
                    transaction.as_mut(),
                    &schema,
                    &security_schema,
                    &maintenance,
                    &badge,
                )
                .await?;

                // `executor_features` is the executor capability inventory,
                // keyed by the org of each executor's issued SVID. Request
                // traffic (hosted placement) only reads it, in the signed org
                // transaction. The executor gateway, which cannot sign an org
                // context, writes it through one cross-org policy scoped to its
                // dedicated login (see `EXECUTOR_FEATURES_GATEWAY_PRIVILEGES`).
                // The table has no sequence.
                let executor_features_table = format!("{schema}.\"executor_features\"");
                converge_forced_tenant_isolation(
                    transaction.as_mut(),
                    &executor_features_table,
                    "org_id",
                    &security_schema,
                    &maintenance,
                )
                .await?;
                sqlx::raw_sql(&format!(
                    "CREATE POLICY {gateway_policy} ON {executor_features_table} \
                       TO {gateway} USING (true) WITH CHECK (true); \
                     GRANT {EXECUTOR_FEATURES_REQUEST_PRIVILEGES} \
                       ON TABLE {executor_features_table} TO {request}; \
                     GRANT {EXECUTOR_FEATURES_GATEWAY_PRIVILEGES} \
                       ON TABLE {executor_features_table} TO {gateway}; \
                     GRANT UPDATE ({gateway_columns}) \
                       ON TABLE {executor_features_table} TO {gateway}; \
                     GRANT SELECT ON TABLE {executor_features_table} TO {maintenance}",
                    gateway_policy = ah_local_db::HOSTED_EXECUTOR_FEATURES_GATEWAY_POLICY,
                    gateway_columns =
                        ah_local_db::HOSTED_EXECUTOR_FEATURES_GATEWAY_UPDATE_COLUMNS.join(", "),
                ))
                .execute(transaction.as_mut())
                .await?;

                // The executor gateway's control plane: `server_nodes`,
                // `executor_gateways`, `issued_svids`, its slice of
                // `commands`, and the presence resolver through which signed
                // requests read their own organization's gateway rows.
                converge_executor_gateway_control_plane(
                    transaction.as_mut(),
                    &schema,
                    &security_schema,
                    &owner,
                    &request,
                    &maintenance,
                    &delivery_worker,
                    &gateway,
                )
                .await?;

                // `share_grants` holds live permalink capability tokens. The
                // owner's mint/list/revoke run in the owning org's signed
                // tenant transaction, so the table takes the same forced
                // floor. Permalink resolution crosses orgs by design (the
                // grantee may be outside the owning org); it reads only
                // through the SECURITY DEFINER resolver, whose NOLOGIN owner
                // gets SELECT and one SELECT-only policy of its own. The
                // request role never matches that policy. The table's text
                // id has no sequence.
                let share_grants_table = format!("{schema}.\"share_grants\"");
                converge_forced_tenant_isolation(
                    transaction.as_mut(),
                    &share_grants_table,
                    "org_id",
                    &security_schema,
                    &maintenance,
                )
                .await?;
                sqlx::raw_sql(&format!(
                    "GRANT {SHARE_GRANTS_REQUEST_PRIVILEGES} ON TABLE {share_grants_table} \
                       TO {request}; \
                     GRANT SELECT ON TABLE {share_grants_table} TO {maintenance}; \
                     GRANT SELECT ON TABLE {share_grants_table} TO {owner}; \
                     CREATE POLICY {resolver_policy} ON {share_grants_table} \
                       FOR SELECT TO {owner} USING (true)",
                    resolver_policy = ah_local_db::HOSTED_SHARE_GRANT_RESOLVER_POLICY,
                ))
                .execute(transaction.as_mut())
                .await?;
                converge_share_grant_resolver(transaction.as_mut(), &schema, &owner, &request)
                    .await?;

                // Tenant tables no hosted path touches: the forced floor with
                // maintenance's gated SELECT and no serving authority at all.
                for unserved_table in UNSERVED_TENANT_TABLES {
                    let unserved_table = format!("{schema}.\"{unserved_table}\"");
                    converge_forced_tenant_isolation(
                        transaction.as_mut(),
                        &unserved_table,
                        "org_id",
                        &security_schema,
                        &maintenance,
                    )
                    .await?;
                    sqlx::query(&format!(
                        "GRANT SELECT ON TABLE {unserved_table} TO {maintenance}"
                    ))
                    .execute(transaction.as_mut())
                    .await?;
                }
                // Tenant-less relations no hosted path touches: no grantee
                // but the owner keeps anything.
                for unserved_table in UNSERVED_TENANTLESS_TABLES {
                    revoke_complete_relation_acl(
                        transaction.as_mut(),
                        &format!("{schema}.\"{unserved_table}\""),
                    )
                    .await?;
                }
                for (unserved_table, column) in UNSERVED_TENANT_SEQUENCES {
                    converge_owned_sequence_acl(
                        transaction.as_mut(),
                        &format!("{schema}.\"{unserved_table}\""),
                        column,
                        None,
                    )
                    .await?;
                }

                // `start_token_uses` is the chat start-token JTI anti-replay
                // set. The platform keeps it out of org RLS on purpose as a
                // worker-direct relation, and its only accessor is
                // `DbJtiSeenSet` on the background worker login. The
                // platform's schema-wide request grant would otherwise let
                // any request transaction read or forge consumed JTIs, or
                // DELETE them to re-enable start-token replay. Remove every
                // request-role privilege (and any PUBLIC one the request login
                // would inherit). The worker's exact direct grant and the
                // relation's RLS-off state are platform-owned and untouched.
                let start_token_table = format!("{schema}.\"start_token_uses\"");
                sqlx::raw_sql(&format!(
                    "REVOKE ALL ON TABLE {start_token_table} FROM PUBLIC; \
                     REVOKE ALL ON TABLE {start_token_table} FROM {request}"
                ))
                .execute(transaction.as_mut())
                .await?;

                sqlx::query(&format!("SET LOCAL ROLE {owner}"))
                    .execute(transaction.as_mut())
                    .await?;
                sqlx::query(&format!(
                    "REVOKE ALL ON SCHEMA {security_schema} FROM SESSION_USER"
                ))
                .execute(transaction.as_mut())
                .await?;
                Ok::<(), sqlx::Error>(())
            }
            .await;
            match result {
                Ok(()) => transaction
                    .commit()
                    .await
                    .map_err(|error| platform_migration_failure("policy_commit", error)),
                Err(error) => {
                    // This is the diagnostic the opaque error used to destroy:
                    // a product-catalog mismatch (historically `column
                    // "agentharborfs_branch_id" does not exist`) surfaces here
                    // and nowhere else.
                    let converge = platform_migration_failure("policy_convergence", error);
                    transaction
                        .rollback()
                        .await
                        .map_err(|error| platform_migration_failure("policy_rollback", error))?;
                    Err(converge)
                }
            }
        }
        .await;
        let unlock = sqlx::migrate::Migrate::unlock(&mut *connection)
            .await
            .map_err(|error| platform_migration_failure("policy_migration_unlock", error));
        match (policy_result, unlock) {
            (Ok(()), Ok(())) => Ok(()),
            _ => Err(MigrationError::PlatformMigration),
        }
    }
    .await;
    let cleanup = close_privileged_product_pool(&pool).await;
    match (operation, cleanup) {
        (Ok(()), Ok(())) => Ok(()),
        _ => Err(MigrationError::PlatformMigration),
    }
}

fn migration_url_with_application_name(raw: &str) -> Result<String, MigrationError> {
    let mut parsed =
        url::Url::parse(raw).map_err(|_| MigrationError::InvalidMigrationCredential)?;
    let query: Vec<(String, String)> = parsed
        .query_pairs()
        .filter(|(name, _)| name != "application_name")
        .map(|(name, value)| (name.into_owned(), value.into_owned()))
        .collect();
    parsed.set_query(None);
    parsed
        .query_pairs_mut()
        .extend_pairs(query)
        .append_pair("application_name", PLATFORM_MIGRATION_APPLICATION_NAME);
    Ok(parsed.to_string())
}

async fn run_product_migration(
    migration_database_url: &str,
    phase: MigrationPhase,
) -> Result<(), MigrationError> {
    let connect_options = PgConnectOptions::from_str(migration_database_url)
        .map_err(|_| MigrationError::InvalidMigrationCredential)?
        .application_name(PRODUCT_MIGRATION_APPLICATION_NAME)
        .disable_statement_logging();
    // A database migrated by the retired pre-genesis chain is dropped and
    // recreated before any pool holds a session in it (`DROP DATABASE` needs
    // the database idle). The cause — including the exact SQL an operator must
    // run when this role may not drop the database — goes to the log; the
    // returned error stays redacted like every other failure of this crate.
    ah_local_db::migrations::recreate_legacy_postgres_database(&connect_options)
        .await
        .map_err(|error| {
            tracing::warn!(
                component = "ah-migrate",
                operation = "product_migration",
                phase = phase.as_str(),
                error = %error,
                "legacy product database could not be recreated from the genesis migration; \
                 the returned error stays redacted as MigrationError::ProductMigration"
            );
            MigrationError::ProductMigration {
                phase: phase.as_str(),
            }
        })?;
    let pool = PgPoolOptions::new()
        .min_connections(1)
        .max_connections(1)
        .connect_with(connect_options)
        .await
        .map_err(|_| MigrationError::ProductConnection)?;

    // `migrate_postgres_to_current` also runs the PostgreSQL data steps after
    // the migrations, on this connection as this migration login and under
    // the same advisory lock: conversions that lift FORCE row-level security,
    // which the `dev` range check refuses inside a migration (today the
    // recording generation backfill of FSA10b; docs/Database-Migrations.md,
    // "Data steps on PostgreSQL"). They run before convergence, so on an
    // established installation they find FORCE set and restore it.
    let operation = match phase {
        MigrationPhase::FullCurrent => ah_local_db::migrate_postgres_to_current(&pool).await,
    }
    .map_err(|error| {
        // The cause goes to the log only (this crate's logging contract,
        // `platform_migration_failure`): it is a PostgreSQL diagnostic or the
        // name of the failed data step, never the URL, because this pool
        // disables statement logging and the error carries no DSN.
        tracing::warn!(
            component = "ah-migrate",
            operation = "product_migration",
            phase = phase.as_str(),
            error = %error,
            "product migration or one of its PostgreSQL data steps failed; the returned \
             error stays redacted as MigrationError::ProductMigration"
        );
        MigrationError::ProductMigration {
            phase: phase.as_str(),
        }
    });
    let cleanup = close_privileged_product_pool(&pool).await;

    match (operation, cleanup) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(error), Ok(())) => Err(error),
        (Ok(()), Err(())) => Err(MigrationError::ProductCleanup),
        (Err(_), Err(())) => Err(MigrationError::ProductMigrationAndCleanup {
            phase: phase.as_str(),
        }),
    }
}

/// Close the unserved, single-connection product pool and synchronize with the
/// PostgreSQL backend's exit. SQLx pool closure alone has no server-side
/// acknowledgement; PostgreSQL 16's timeout-bearing self-termination call does.
async fn close_privileged_product_pool(pool: &PgPool) -> Result<(), ()> {
    let mut connection = match pool.acquire().await {
        Ok(connection) => connection,
        Err(_) => {
            pool.close().await;
            return Err(());
        }
    };
    let close = pool.close();
    let self_termination_confirmed =
        if sqlx::query("RESET ROLE").execute(&mut *connection).await.is_ok() {
            let termination = sqlx::query_scalar::<_, bool>(
                "SELECT pg_catalog.pg_terminate_backend(pg_catalog.pg_backend_pid(), 5000)",
            )
            .fetch_one(&mut *connection)
            .await;
            matches!(
                &termination,
                Err(sqlx::Error::Database(database)) if database.code().as_deref() == Some("57P01")
            )
        } else {
            false
        };
    let _ = connection.detach().close_hard().await;
    close.await;

    if self_termination_confirmed && pool.size() == 0 {
        Ok(())
    } else {
        Err(())
    }
}

fn is_postgres_url(value: &str) -> bool {
    value.starts_with("postgres://") || value.starts_with("postgresql://")
}

const MIGRATION_ALLOWED: &[&str] = &[MIGRATION_DATABASE_URL_ENV, ORG_CONTEXT_HMAC_KEY_ENV];
const MIGRATION_REQUIRED: &[&str] = &[MIGRATION_DATABASE_URL_ENV, ORG_CONTEXT_HMAC_KEY_ENV];
const SERVING_ALLOWED: &[&str] = &[
    "AH_API_KEY",
    "AH_BILLING_API_TOKEN",
    "AH_BILLING_PROJECTION_KEY",
    "AH_BILLING_URL",
    "AH_BYO_EXECUTOR_ENABLED",
    "AH_CANONICAL_ORIGIN",
    "AH_EXECUTOR_CREDENTIAL_KEY",
    "AH_EXECUTOR_GATEWAY_URL",
    "AH_EXECUTOR_SVID_CA_CERT_FILE",
    "AH_EXECUTOR_SVID_CA_KEY_FILE",
    "AH_EXECUTOR_TRUST_DOMAIN",
    "AH_FRONT_DOOR_ORIGIN_HOSTS",
    // Inbound message API adapter keys (Communication-Channels.md "The
    // inbound message API").
    "AH_INBOUND_EMAIL_KEYS",
    "AH_INBOUND_EMAIL_REVOKED_KEY_IDS",
    // Self-hosted inbound backends (Communication-Channels.md "IMAP source",
    // "Relay webhooks"): the catch-all mailbox password and the relay
    // providers' webhook secrets (SendGrid's is a signature public key).
    "AH_INBOUND_EMAIL_IMAP_PASSWORD",
    "AH_INBOUND_EMAIL_MAILGUN_SIGNING_KEY",
    "AH_INBOUND_EMAIL_POSTMARK_BASIC_AUTH",
    "AH_INBOUND_EMAIL_SENDGRID_VERIFICATION_KEY",
    // Seals login mail held for a pending login in the serving database
    // (Communication-Channels.md "Held mail is encrypted"); every replica
    // holds the same key.
    "AH_INBOUND_LOGIN_MAIL_KEY",
    "AH_JWT_AUDIENCE",
    "AH_JWT_ISSUER",
    "AH_JWT_SECRET",
    "AH_MAINTENANCE_DATABASE_URL",
    "AH_ORG_CONTEXT_HMAC_KEY",
    "AH_MANAGED_EXECUTOR_ENABLED",
    "AH_MARKETING_ROOT",
    "AH_PUBLIC_BASE_URL",
    "AH_SDK_TOKEN_HMAC_KEY",
    "AH_SERVING_DATABASE_URL",
    "AH_WORKER_DATABASE_URL",
    "AH_SMTP_FROM",
    "AH_SMTP_HOST",
    "AH_SMTP_IMPLICIT_TLS",
    "AH_SMTP_PASSWORD",
    "AH_SMTP_PORT",
    "AH_SMTP_USERNAME",
    "PLATFORM_BASE_URL",
    "SSO_SECRETS_KEK",
    "SSO_SECRETS_KEK_ID",
];
const SERVING_REQUIRED: &[&str] = &[
    "AH_SERVING_DATABASE_URL",
    "AH_WORKER_DATABASE_URL",
    "AH_MAINTENANCE_DATABASE_URL",
    ORG_CONTEXT_HMAC_KEY_ENV,
    // Signs SDK tokens, so every replica verifies every other replica's,
    // before and after a restart (specs/Task-Orchestration-SDK.md).
    "AH_SDK_TOKEN_HMAC_KEY",
    // Seals executor credential grants; the executor gateways hold the same
    // key to open them (Durable-Execution-State-and-HA.md §4).
    "AH_EXECUTOR_CREDENTIAL_KEY",
];
const SERVING_FORBIDDEN: &[&str] = &[
    "DATABASE_URL",
    "AH_DATABASE_URL",
    MIGRATION_DATABASE_URL_ENV,
    "MIGRATION_DATABASE_URL",
    "OWNER_DATABASE_URL",
    "PGDATABASE",
    "PGHOST",
    "PGHOSTADDR",
    "PGPASSFILE",
    "PGPASSWORD",
    "PGPORT",
    "PGSERVICE",
    "PGSERVICEFILE",
    "PGUSER",
];

/// Credential-free preflight report. It contains variable names and logical
/// source labels only; neither paths nor values are serialized.
#[derive(Debug, Serialize, Eq, PartialEq)]
pub struct CredentialPreflightReport {
    pub schema: &'static str,
    pub status: &'static str,
    pub sources: Vec<CredentialSourceReport>,
}

/// One logical environment source in a preflight report.
#[derive(Debug, Serialize, Eq, PartialEq)]
pub struct CredentialSourceReport {
    pub plane: &'static str,
    pub allowed_variables: Vec<&'static str>,
    pub observed_variables: Vec<String>,
}

/// Sanitized preflight failures. Messages identify variable names and logical
/// planes, never environment values or filesystem paths.
#[derive(Debug, thiserror::Error, Eq, PartialEq)]
pub enum PreflightError {
    #[error("migration and serving environment files resolve to the same file")]
    AliasedFiles,
    #[error("{plane} environment file could not be read")]
    UnreadableFile { plane: &'static str },
    #[error("{plane} environment file has invalid syntax at line {line}")]
    InvalidSyntax { plane: &'static str, line: usize },
    #[error("{plane} environment is missing required variable {variable}")]
    MissingVariable {
        plane: &'static str,
        variable: &'static str,
    },
    #[error("{plane} environment contains forbidden or unknown variable {variable}")]
    ForbiddenVariable {
        plane: &'static str,
        variable: String,
    },
}

/// Validate disjoint migration and serving environment files and return a
/// value-free, deterministic allowlist/provenance report.
pub fn preflight_credential_files(
    migration_file: &Path,
    serving_file: &Path,
) -> Result<CredentialPreflightReport, PreflightError> {
    let migration_canonical = std::fs::canonicalize(migration_file)
        .map_err(|_| PreflightError::UnreadableFile { plane: "migration" })?;
    let serving_canonical = std::fs::canonicalize(serving_file)
        .map_err(|_| PreflightError::UnreadableFile { plane: "serving" })?;
    if files_alias(&migration_canonical, &serving_canonical) {
        return Err(PreflightError::AliasedFiles);
    }

    let migration = environment_variable_names(migration_file, "migration")?;
    let serving = environment_variable_names(serving_file, "serving")?;
    validate_variables(
        "migration",
        &migration,
        MIGRATION_ALLOWED,
        MIGRATION_REQUIRED,
    )?;
    for forbidden in SERVING_FORBIDDEN {
        if serving.contains(*forbidden) {
            return Err(PreflightError::ForbiddenVariable {
                plane: "serving",
                variable: (*forbidden).to_string(),
            });
        }
    }
    for variable in &serving {
        if variable.ends_with("DATABASE_URL") && !SERVING_REQUIRED.contains(&variable.as_str()) {
            return Err(PreflightError::ForbiddenVariable {
                plane: "serving",
                variable: variable.clone(),
            });
        }
    }
    validate_variables("serving", &serving, SERVING_ALLOWED, SERVING_REQUIRED)?;

    Ok(CredentialPreflightReport {
        schema: "agent-harbor.credential-preflight.v1",
        status: "pass",
        sources: vec![
            CredentialSourceReport {
                plane: "migration",
                allowed_variables: MIGRATION_ALLOWED.to_vec(),
                observed_variables: migration.into_iter().collect(),
            },
            CredentialSourceReport {
                plane: "serving",
                allowed_variables: SERVING_ALLOWED.to_vec(),
                observed_variables: serving.into_iter().collect(),
            },
        ],
    })
}

fn files_alias(first: &Path, second: &Path) -> bool {
    if first == second {
        return true;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;

        if let (Ok(first), Ok(second)) = (std::fs::metadata(first), std::fs::metadata(second)) {
            return first.dev() == second.dev() && first.ino() == second.ino();
        }
    }
    false
}

fn validate_variables(
    plane: &'static str,
    observed: &BTreeSet<String>,
    allowed: &[&'static str],
    required: &[&'static str],
) -> Result<(), PreflightError> {
    for variable in observed {
        if !allowed.contains(&variable.as_str()) {
            return Err(PreflightError::ForbiddenVariable {
                plane,
                variable: variable.clone(),
            });
        }
    }
    for required_variable in required {
        if !observed.contains(*required_variable) {
            return Err(PreflightError::MissingVariable {
                plane,
                variable: required_variable,
            });
        }
    }
    Ok(())
}

fn environment_variable_names(
    path: &Path,
    plane: &'static str,
) -> Result<BTreeSet<String>, PreflightError> {
    let contents =
        std::fs::read_to_string(path).map_err(|_| PreflightError::UnreadableFile { plane })?;
    let mut variables = BTreeSet::new();
    for (index, raw_line) in contents.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line);
        let (name, _) = line.split_once('=').ok_or(PreflightError::InvalidSyntax {
            plane,
            line: index + 1,
        })?;
        let name = name.trim();
        let valid = !name.is_empty()
            && name.bytes().enumerate().all(|(position, byte)| {
                byte == b'_' || byte.is_ascii_uppercase() || (position > 0 && byte.is_ascii_digit())
            });
        if !valid {
            return Err(PreflightError::InvalidSyntax {
                plane,
                line: index + 1,
            });
        }
        variables.insert(name.to_string());
    }
    Ok(variables)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{File, OpenOptions};
    use std::io::Write as _;

    /// The tenant isolation registry of specs/Hosted-Tenant-Isolation.md
    /// checked against the grants this crate converges.
    mod tenant_isolation_registry;

    /// `prewarm_claims` under the hosted request login, through
    /// [`run_migration`] with the platform's half emulated.
    mod prewarm_claims_tenant_isolation;

    /// `session_owners`, `singleton_leases` and `inventory_leases` under the
    /// hosted request login and the owning node login, through
    /// [`run_migration`] with the platform's half emulated.
    mod hub_ha_tables_tenant_isolation;

    const TEST_ORG_CONTEXT_KEY_HEX: &str =
        "abababababababababababababababababababababababababababababababab";

    /// A migrator that refuses, for the tests in THIS crate.
    ///
    /// Everything exercised here — phase parsing, credential preflight, the
    /// redacted-key contract, the application-name rewrite — happens strictly
    /// before the hosted half is reached, so the stub's only job is to satisfy
    /// the type and to make it impossible for one of these tests to silently
    /// start depending on a real hosted migration. Refusing rather than
    /// succeeding is the fail-closed choice: a stub that returned `Ok(())`
    /// would let a future test "pass" a `run_migration` that migrated nothing.
    /// The DATABASE fixtures for the hosted half live in
    /// `platform/crates/ah-migrate-hosted/tests/migration_pg.rs`, where the
    /// real commercial implementation is available.
    struct RefusingHostedMigrator;

    impl HostedPlatformMigrator for RefusingHostedMigrator {
        fn migrate_hosted_database<'a>(
            &'a self,
            _request: HostedMigrationRequest,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<
                        Output = Result<(), ah_hosted_catalog::HostedMigrationRejection>,
                    > + Send
                    + 'a,
            >,
        > {
            Box::pin(async {
                Err(ah_hosted_catalog::HostedMigrationRejection::new(
                    "ah-migrate's own unit tests do not reach the hosted migration",
                ))
            })
        }
    }

    fn refusing_hosted_migrator() -> Arc<dyn HostedPlatformMigrator> {
        Arc::new(RefusingHostedMigrator)
    }

    struct TestLog {
        path: std::path::PathBuf,
        file: File,
        passed: bool,
    }

    impl TestLog {
        fn new(name: &str) -> Self {
            let directory = std::env::temp_dir().join("ah-migrate-test-logs");
            std::fs::create_dir_all(&directory).expect("create test log directory");
            let path = directory.join(format!("{name}-{}.log", uuid::Uuid::new_v4()));
            let file = OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&path)
                .expect("create unique test log");
            Self {
                path,
                file,
                passed: false,
            }
        }

        fn record(&mut self, message: &str) {
            writeln!(self.file, "{message}").expect("write test log");
        }

        fn pass(mut self) {
            self.passed = true;
            self.file.flush().expect("flush test log");
        }
    }

    #[allow(clippy::disallowed_methods)]
    impl Drop for TestLog {
        fn drop(&mut self) {
            if !self.passed && std::thread::panicking() {
                let size = self.file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
                eprintln!("test log: {} ({size} bytes)", self.path.display());
            }
        }
    }

    /// A `tracing` writer that accumulates rendered events in memory so a test
    /// can assert on what the migrator actually logged.
    #[derive(Clone)]
    struct CapturedLog(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for CapturedLog {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().expect("captured log mutex").extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl tracing_subscriber::fmt::MakeWriter<'_> for CapturedLog {
        type Writer = Self;

        fn make_writer(&self) -> Self::Writer {
            self.clone()
        }
    }

    /// Render `emit`'s `tracing` output to a string.
    fn captured_tracing<T>(emit: impl FnOnce() -> T) -> (T, String) {
        let buffer = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let subscriber = tracing_subscriber::fmt()
            .with_writer(CapturedLog(std::sync::Arc::clone(&buffer)))
            .with_max_level(tracing::Level::WARN)
            .with_ansi(false)
            .finish();
        let value = tracing::subscriber::with_default(subscriber, emit);
        let rendered = String::from_utf8(buffer.lock().expect("captured log mutex").clone())
            .expect("captured log is UTF-8");
        (value, rendered)
    }

    /// Regression for the diagnostic gap that turned one migration bug into
    /// eleven identical `PlatformMigration` failures: the cause must reach the
    /// log, and must NOT reach the returned error.
    ///
    /// Both directions matter. Logging nothing destroys the diagnostic (the real
    /// incident was a one-line `column "agentharborfs_branch_id" does not
    /// exist`); returning the cause would put a credential-bearing DSN into
    /// operator-visible output, which `MigrationError`'s doc comment forbids.
    #[test]
    fn platform_migration_failures_are_logged_and_still_returned_redacted() {
        let mut log = TestLog::new("platform_migration_failures_are_logged");
        let cause = "error returned from database: column \
                     \"agentharborfs_branch_id\" does not exist";
        let (returned, rendered) =
            captured_tracing(|| platform_migration_failure("policy_convergence", cause));
        log.record(&rendered);

        assert_eq!(
            returned,
            MigrationError::PlatformMigration,
            "the returned error must stay the redacted platform-migration variant"
        );
        assert!(
            rendered.contains("policy_convergence"),
            "the log must name WHICH phase failed so the three phases stop \
             sharing one label; rendered={rendered}"
        );
        assert!(
            rendered.contains("agentharborfs_branch_id"),
            "the log must carry the recoverable cause; rendered={rendered}"
        );
        assert!(
            rendered.contains("ah-migrate"),
            "the log must carry the `component` field the logging guidelines \
             prescribe; rendered={rendered}"
        );

        // The returned error is what operator-facing output prints. It must
        // reveal nothing beyond the variant's own static message.
        let displayed = returned.to_string();
        assert!(
            !displayed.contains("agentharborfs_branch_id") && !displayed.contains("column"),
            "the returned error must not carry the cause: {displayed}"
        );

        // A structural precondition has no error value, only a constant detail.
        let (violation, rendered) = captured_tracing(|| {
            platform_migration_violation("policy_relation_probe", "detail-under-test")
        });
        log.record(&rendered);
        assert_eq!(violation, MigrationError::PlatformMigration);
        assert!(
            rendered.contains("policy_relation_probe") && rendered.contains("detail-under-test"),
            "a precondition violation must log its phase and detail; rendered={rendered}"
        );
        assert!(
            !violation.to_string().contains("detail-under-test"),
            "a precondition violation must not leak its detail into the returned error"
        );
        log.pass();
    }

    fn env_file(directory: &tempfile::TempDir, name: &str, contents: &str) -> std::path::PathBuf {
        let path = directory.path().join(name);
        let mut file = std::fs::File::create(&path).expect("create env fixture");
        file.write_all(contents.as_bytes()).expect("write env fixture");
        path
    }

    #[test]
    fn credential_preflight_reports_names_without_values() {
        let mut log = TestLog::new("credential_preflight_reports_names_without_values");
        log.record("constructing disjoint migration and serving environment fixtures");
        let directory = tempfile::tempdir().expect("tempdir");
        let secret = "credential-value-that-must-never-appear";
        let migration = env_file(
            &directory,
            "migration.env",
            &format!(
                "{MIGRATION_DATABASE_URL_ENV}=postgresql://owner:{secret}@db/app\n\
                 {ORG_CONTEXT_HMAC_KEY_ENV}={TEST_ORG_CONTEXT_KEY_HEX}\n"
            ),
        );
        let serving = env_file(
            &directory,
            "serving.env",
            &format!(
                "AH_SERVING_DATABASE_URL=postgresql://request:{secret}@db/app\n\
                 AH_WORKER_DATABASE_URL=postgresql://worker:{secret}@db/app\n\
                 AH_MAINTENANCE_DATABASE_URL=postgresql://jit:{secret}@db/app\n\
                 {ORG_CONTEXT_HMAC_KEY_ENV}={TEST_ORG_CONTEXT_KEY_HEX}\n\
                 AH_SDK_TOKEN_HMAC_KEY={secret}\n\
                 AH_EXECUTOR_CREDENTIAL_KEY={secret}\n\
                 AH_JWT_SECRET={secret}\n"
            ),
        );
        // Batch S2: every replica signs SDK tokens with one key and seals
        // executor credential grants with another; a serving file without
        // either is refused before anything starts.
        for required in ["AH_SDK_TOKEN_HMAC_KEY", "AH_EXECUTOR_CREDENTIAL_KEY"] {
            let without = env_file(
                &directory,
                &format!("serving-without-{required}.env"),
                &std::fs::read_to_string(&serving)
                    .expect("read serving fixture")
                    .lines()
                    .filter(|line| !line.starts_with(&format!("{required}=")))
                    .map(|line| format!("{line}\n"))
                    .collect::<String>(),
            );
            assert_eq!(
                preflight_credential_files(&migration, &without),
                Err(PreflightError::MissingVariable {
                    plane: "serving",
                    variable: required,
                })
            );
        }

        let report = preflight_credential_files(&migration, &serving).expect("preflight");
        let rendered = serde_json::to_string(&report).expect("serialize report");
        assert!(!rendered.contains(secret));
        assert!(rendered.contains(MIGRATION_DATABASE_URL_ENV));
        assert!(rendered.contains("AH_SERVING_DATABASE_URL"));
        assert!(rendered.contains("AH_WORKER_DATABASE_URL"));
        assert!(rendered.contains("AH_MAINTENANCE_DATABASE_URL"));
        assert!(rendered.contains(ORG_CONTEXT_HMAC_KEY_ENV));
        log.record("value-free report contained only expected variable names");
        log.pass();
    }

    #[test]
    fn credential_preflight_rejects_aliases_and_owner_visibility() {
        let mut log = TestLog::new("credential_preflight_rejects_aliases_and_owner_visibility");
        log.record("checking identical path and owner variable refusal");
        let directory = tempfile::tempdir().expect("tempdir");
        let migration = env_file(
            &directory,
            "migration.env",
            &format!(
                "{MIGRATION_DATABASE_URL_ENV}=postgresql://owner@db/app\n\
                 {ORG_CONTEXT_HMAC_KEY_ENV}={TEST_ORG_CONTEXT_KEY_HEX}\n"
            ),
        );
        assert_eq!(
            preflight_credential_files(&migration, &migration),
            Err(PreflightError::AliasedFiles)
        );

        let serving = env_file(
            &directory,
            "serving.env",
            "AH_SERVING_DATABASE_URL=postgresql://request@db/app\n\
             AH_WORKER_DATABASE_URL=postgresql://worker@db/app\n\
             AH_MAINTENANCE_DATABASE_URL=postgresql://jit@db/app\n\
             AH_ORG_CONTEXT_HMAC_KEY=abababababababababababababababababababababababababababababababab\n\
             DATABASE_URL=postgresql://owner@db/app\n",
        );
        assert_eq!(
            preflight_credential_files(&migration, &serving),
            Err(PreflightError::ForbiddenVariable {
                plane: "serving",
                variable: "DATABASE_URL".to_string(),
            })
        );
        log.record("aliases and serving owner visibility were rejected");
        log.pass();
    }

    #[cfg(unix)]
    #[test]
    fn credential_preflight_rejects_symlink_and_hardlink_aliases() {
        use std::os::unix::fs::symlink;

        let mut log = TestLog::new("credential_preflight_rejects_symlink_and_hardlink_aliases");
        log.record("checking symlink and same-inode hardlink aliases");
        let directory = tempfile::tempdir().expect("tempdir");
        let migration = env_file(
            &directory,
            "migration.env",
            &format!("{MIGRATION_DATABASE_URL_ENV}=postgresql://owner@db/app\n"),
        );
        let symlink_path = directory.path().join("serving-symlink.env");
        symlink(&migration, &symlink_path).expect("create symlink alias");
        assert_eq!(
            preflight_credential_files(&migration, &symlink_path),
            Err(PreflightError::AliasedFiles)
        );

        let hardlink_path = directory.path().join("serving-hardlink.env");
        std::fs::hard_link(&migration, &hardlink_path).expect("create hardlink alias");
        assert_eq!(
            preflight_credential_files(&migration, &hardlink_path),
            Err(PreflightError::AliasedFiles)
        );
        log.record("both filesystem alias forms were rejected");
        log.pass();
    }

    #[test]
    fn migration_phase_has_no_ambiguous_default() {
        let mut log = TestLog::new("migration_phase_has_no_ambiguous_default");
        log.record("checking the complete explicit phase spelling set");
        assert_eq!("full-current".parse(), Ok(MigrationPhase::FullCurrent));
        assert_eq!(
            "".parse::<MigrationPhase>(),
            Err(MigrationError::InvalidPhase)
        );
        // The retired in-place upgrade phases must not be accepted: a legacy
        // database is recreated from genesis by `full-current`.
        for retired in ["legacy-signed-context", "schema-only-expansion"] {
            assert_eq!(
                retired.parse::<MigrationPhase>(),
                Err(MigrationError::InvalidPhase),
                "{retired} must be rejected"
            );
        }
        log.record("missing and retired phases were rejected");
        log.pass();
    }

    #[test]
    fn migration_config_requires_exact_redacted_org_context_key() {
        let log = TestLog::new("migration_config_requires_exact_redacted_org_context_key");
        let lookup = |key: &str| match key {
            MIGRATION_DATABASE_URL_ENV => Some("postgresql://owner@db/app".to_string()),
            ORG_CONTEXT_HMAC_KEY_ENV => Some(TEST_ORG_CONTEXT_KEY_HEX.to_string()),
            _ => None,
        };
        let config = MigrationConfig::from_lookup(
            MigrationPhase::FullCurrent,
            refusing_hosted_migrator(),
            lookup,
        )
        .expect("exact 32-byte key accepted");
        let key_debug = format!("{:?}", config.org_context_key);
        assert!(key_debug.contains("[REDACTED]"));
        assert!(!key_debug.contains(TEST_ORG_CONTEXT_KEY_HEX));

        let missing = match MigrationConfig::from_lookup(
            MigrationPhase::FullCurrent,
            refusing_hosted_migrator(),
            |key| {
                (key == MIGRATION_DATABASE_URL_ENV).then(|| "postgresql://owner@db/app".to_string())
            },
        ) {
            Ok(_) => panic!("missing key must fail closed"),
            Err(error) => error,
        };
        assert_eq!(missing, MigrationError::MissingOrgContextKey);

        let invalid = match MigrationConfig::from_lookup(
            MigrationPhase::FullCurrent,
            refusing_hosted_migrator(),
            |key| match key {
                MIGRATION_DATABASE_URL_ENV => Some("postgresql://owner@db/app".to_string()),
                ORG_CONTEXT_HMAC_KEY_ENV => Some("too-short".to_string()),
                _ => None,
            },
        ) {
            Ok(_) => panic!("wrong-length key must fail closed"),
            Err(error) => error,
        };
        assert_eq!(invalid, MigrationError::InvalidOrgContextKey);
        log.pass();
    }

    #[test]
    fn platform_migration_application_name_is_canonical_and_preserves_other_parameters() {
        let mut log = TestLog::new(
            "platform_migration_application_name_is_canonical_and_preserves_other_parameters",
        );
        let rewritten = migration_url_with_application_name(
            "postgresql://owner:secret@db.example/app?sslmode=require&application_name=caller&target_session_attrs=read-write",
        )
        .expect("rewrite valid PostgreSQL URL");
        let parsed = url::Url::parse(&rewritten).expect("parse rewritten URL");
        let pairs: Vec<(String, String)> = parsed
            .query_pairs()
            .map(|(name, value)| (name.into_owned(), value.into_owned()))
            .collect();
        assert!(pairs.contains(&("sslmode".to_string(), "require".to_string())));
        assert!(pairs.contains(&("target_session_attrs".to_string(), "read-write".to_string(),)));
        let application_names: Vec<&str> = pairs
            .iter()
            .filter_map(|(name, value)| (name == "application_name").then_some(value.as_str()))
            .collect();
        assert_eq!(
            application_names,
            vec![PLATFORM_MIGRATION_APPLICATION_NAME],
            "caller application_name must be replaced, never duplicated or retained"
        );
        log.record("canonical platform identity replaced caller value and preserved other query parameters");
        log.pass();
    }

    /// Owned serial sequences of tables that are not in
    /// [`UNSERVED_TENANT_TABLES`], as `(table, column)`. Each is converged
    /// somewhere other than [`UNSERVED_TENANT_SEQUENCES`]: `events`,
    /// `login_requests`, `fs_snapshots`, `chat_org_installs` and `workspaces`
    /// by their own `converge_owned_sequence_acl` call in
    /// `converge_session_delivery_policy`, and the rest by the platform's
    /// product-table registry (`platform/crates/ah-platform-api/src/schema`).
    /// A table added here must first get that handling.
    const SEQUENCES_CONVERGED_ELSEWHERE: [(&str, &str); 14] = [
        ("audit_events", "id"),
        ("channel_messages", "id"),
        ("chat_org_installs", "id"),
        ("chat_rbac_mappings", "id"),
        ("chat_room_bindings", "id"),
        ("chat_user_bindings", "id"),
        ("events", "id"),
        ("feedback_requests", "id"),
        ("fs_snapshots", "id"),
        ("login_requests", "id"),
        ("repos", "id"),
        ("scheduled_tasks_wakeup_signals", "id"),
        ("task_launch_params", "id"),
        ("workspaces", "id"),
    ];

    /// Migrate a fresh PostgreSQL database with the product migrations and
    /// require that every sequence they create is owned by a table column and
    /// converged: a sequence of an unserved table must be in
    /// [`UNSERVED_TENANT_SEQUENCES`], whose ACL convergence strips, and any
    /// other one in [`SEQUENCES_CONVERGED_ELSEWHERE`]. A new serial column then
    /// fails here, naming its table and sequence, instead of failing the hosted
    /// boot check with `sequence_acl=false`. Needs `DATABASE_URL` (run under
    /// `scripts/with-ephemeral-postgres.sh`); its absence fails the test.
    #[tokio::test(flavor = "multi_thread")]
    async fn every_migration_owned_sequence_is_converged() {
        let mut log = TestLog::new("every_migration_owned_sequence_is_converged");
        let admin_url =
            std::env::var("DATABASE_URL").ok().filter(|url| is_postgres_url(url)).expect(
                "DATABASE_URL must name a PostgreSQL database (run under \
                 scripts/with-ephemeral-postgres.sh); refusing a vacuous pass",
            );
        let admin_options = PgConnectOptions::from_str(&admin_url).expect("parse DATABASE_URL");
        let mut admin = sqlx::PgConnection::connect_with(&admin_options)
            .await
            .expect("connect to the admin database");
        let database = format!("ah_migrate_sequences_{}", uuid::Uuid::new_v4().simple());
        sqlx::raw_sql(&format!("CREATE DATABASE \"{database}\""))
            .execute(&mut admin)
            .await
            .expect("create the fresh database");

        let pool = PgPoolOptions::new()
            .max_connections(1)
            .connect_with(admin_options.clone().database(&database))
            .await
            .expect("connect to the fresh database");
        ah_local_db::migrate_postgres_to_current(&pool)
            .await
            .expect("product migrations apply to a fresh database");
        // Every sequence in the product schema, with the table column that
        // owns it (serial, bigserial and identity columns alike), if any.
        let sequences: Vec<(String, Option<String>, Option<String>)> = sqlx::query_as(
            "SELECT CAST(sequence.relname AS TEXT), CAST(owner_table.relname AS TEXT), \
                    CAST(owner_column.attname AS TEXT) \
             FROM pg_catalog.pg_class sequence \
             JOIN pg_catalog.pg_namespace namespace ON namespace.oid = sequence.relnamespace \
             LEFT JOIN pg_catalog.pg_depend dependency \
               ON dependency.classid = 'pg_catalog.pg_class'::regclass \
              AND dependency.objid = sequence.oid \
              AND dependency.refclassid = 'pg_catalog.pg_class'::regclass \
              AND dependency.deptype IN ('a', 'i') \
             LEFT JOIN pg_catalog.pg_class owner_table ON owner_table.oid = dependency.refobjid \
             LEFT JOIN pg_catalog.pg_attribute owner_column \
               ON owner_column.attrelid = dependency.refobjid \
              AND owner_column.attnum = dependency.refobjsubid \
             WHERE namespace.nspname = 'public' AND sequence.relkind = 'S' \
             ORDER BY 1",
        )
        .fetch_all(&pool)
        .await
        .expect("enumerate the migrated sequences");
        pool.close().await;
        sqlx::raw_sql(&format!("DROP DATABASE \"{database}\" WITH (FORCE)"))
            .execute(&mut admin)
            .await
            .expect("drop the fresh database");
        admin.close().await.expect("close the admin connection");

        let mut problems = Vec::new();
        let mut covered = BTreeSet::new();
        for (sequence, table, column) in &sequences {
            let (Some(table), Some(column)) = (table, column) else {
                problems.push(format!(
                    "sequence {sequence} is owned by no table column, so no convergence handles it"
                ));
                continue;
            };
            let key = (table.as_str(), column.as_str());
            if UNSERVED_TENANT_TABLES.contains(&key.0) {
                if !UNSERVED_TENANT_SEQUENCES.contains(&key) {
                    problems.push(format!(
                        "unserved table {table} owns sequence {sequence} on column {column}, \
                         missing from UNSERVED_TENANT_SEQUENCES"
                    ));
                }
            } else if !SEQUENCES_CONVERGED_ELSEWHERE.contains(&key) {
                problems.push(format!(
                    "table {table} owns sequence {sequence} on column {column}, which no \
                     reviewed convergence covers (add it to UNSERVED_TENANT_SEQUENCES or \
                     SEQUENCES_CONVERGED_ELSEWHERE once it is handled)"
                ));
            }
            covered.insert(key);
            log.record(&format!("{table}.{column} -> {sequence}"));
        }
        for key in UNSERVED_TENANT_SEQUENCES.iter().chain(SEQUENCES_CONVERGED_ELSEWHERE.iter()) {
            if !covered.contains(key) {
                problems.push(format!(
                    "{}.{} is registered but the migrations create no sequence for it",
                    key.0, key.1
                ));
            }
        }
        assert!(
            problems.is_empty(),
            "migration-created sequences and their convergence disagree:\n{}",
            problems.join("\n")
        );
        log.pass();
    }
}
