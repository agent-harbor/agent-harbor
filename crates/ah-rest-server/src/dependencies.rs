// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Dependency wiring for the REST server

use crate::{
    agentharborfs_snapshots::AgentHarborFsSnapshotService,
    ahr_events::{self, AhrEventWriterRegistry},
    config::ServerConfig,
    executor::TaskExecutor,
    models::{DatabaseSessionStore, SessionStore},
    starting_point_image_launcher::{
        ProviderNativeImageLauncher, RoutedProviderNativeImageLauncher,
    },
    state::AppState,
};
use ah_bot_manager::{
    ChannelStore, DbChannelStore, PlatformTokenSource, RealTelegramApiClient, SupervisorChannelRow,
    TelegramApiClient, TenantDataKeyManager, TokenCipher,
};
use ah_config_types::starting_point::StartingPointConfig;
use ah_core::channel_registry::{ChannelRegistration, ChannelRegistry};
use ah_core::communication::ChannelRouter;
use ah_core::structured_prompt::StructuredPromptDeliveryError;
use ah_core::task_manager_wire::TaskManagerMessage;
use ah_local_db::{
    Database, RecordingsIndexStore, TenantContext, TenantId, TenantTransactionContext,
};
use ah_starting_point::branch_maintenance::BranchMaintenanceService;
use anyhow::{Context, Result};
use async_trait::async_trait;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::sync::broadcast;

/// Boolean columns returned by the exact audit-table posture probe.
type AuditTablePosture = (bool, bool, bool, bool, bool, bool, bool, bool);

/// Boolean columns returned by the session-supervision ledger posture probe:
/// RLS enabled, RLS forced, safe owner, exact tenant policy, exact maintenance
/// policy, exact policy count, effective grants, exact direct ACL.
type SessionSupervisionLedgerPosture = (bool, bool, bool, bool, bool, bool, bool, bool);

/// Boolean columns returned by the signed-request tenant relation posture
/// probe: RLS enabled, RLS forced, safe owner, exact tenant policy, exact
/// maintenance policy, exact definer-owner resolver policy (vacuously true
/// when none is expected), exact policy count, exact effective grants, exact
/// direct ACL, owned sequences without any non-owner authority, and the
/// exact column ACL (no column privilege for any role when the relation grants
/// the request role nothing, exactly the request role's listed non-grantable
/// column privileges when it lists some, and vacuously true otherwise).
type SignedRequestTenantRelationPosture = (
    bool,
    bool,
    bool,
    bool,
    bool,
    bool,
    bool,
    bool,
    bool,
    bool,
    bool,
);

/// Boolean columns returned by the share-grant resolver posture probe:
/// exactly one routine of that name, SECURITY DEFINER, owned by the platform
/// schema owner, exact pinned search path, exact shape (plain STABLE SQL
/// function, not leakproof, exact arguments and result), exact body, exact
/// direct ACL (request EXECUTE only, no PUBLIC), exact effective EXECUTE.
type RequestDefinerPosture = (bool, bool, bool, bool, bool, bool, bool, bool);

/// Genesis tenant relations outside the pinned platform registry whose every
/// hosted accessor runs in the signed tenant transaction. ah-migrate converges
/// them to the forced tenant floor (`REQUEST_SIGNED_TENANT_TABLES` in
/// `crates/ah-migrate/src/lib.rs`); each entry is the exact effective request
/// privilege set and the request role's exact direct privilege set on every
/// sequence the relation owns, both sorted and comma-separated (an empty set
/// means no non-owner grantee at all). `events` has no hosted writer, so the
/// request role only reads it and gets nothing on its id sequence.
/// `login_requests` is never deleted, and its inserts draw from the owned
/// `login_requests_id_seq`. `fs_snapshots` (the REST timeline's snapshot
/// metadata and the registry of executor-held snapshots) is read, inserted and
/// deleted (an executor-held snapshot's entry, once its executor deleted it),
/// never updated, and its inserts need only USAGE on `fs_snapshots_id_seq`.
/// Only the local daemon writes `cloud_image_intents`
/// and `image_gc_reconciliation_runs`; hosted serving only reads them for the
/// starting-point image-GC status. No hosted path writes `org_executor_policies`, so
/// the request role only reads it (a tenant request must not lift its own
/// org's revocation). `policy_decision_log` is an append-only audit chain:
/// SELECT and INSERT only, never UPDATE or DELETE. `task_operations` is not
/// here: the background login's orphan sweep and progress-driver scan read it
/// through SELECT-only policies scoped to that login, which puts it outside
/// this class ([`validate_real_hosted_task_operations_posture`]).
/// `task_wait_events` has this class's posture but is converged and checked
/// beside `task_operations`, whose operations it serves
/// ([`validate_real_hosted_task_wait_events_posture`]). The execution profile
/// relations (published revisions, bindings, binding revisions) are immutable
/// history: SELECT and INSERT only, and their text keys have no sequence; so
/// are the execution contracts admission persists before dispatch. Binding
/// budgets are set, topped up and removed by their routes (all four
/// privileges); conversation dispatches advance through their states and are
/// never deleted (no DELETE). Neither has a sequence. The login-mailbox owner
/// rows are set up, rotated, updated with their pending login's profile and
/// revoked by the `/api/v1/login-mailboxes` routes (all four privileges, no
/// sequence). Imported sessions are registered, read and given new
/// native-file values by the import route and read by the recording routes
/// (no DELETE: only their session's deletion cascades to them; no sequence).
/// Session prompt snapshots (Enabled-Practices EP2) are recorded once and read
/// back by the dispatch of a session placed on an organization's executor,
/// signed for the session's organization: SELECT and INSERT only, no
/// sequence. The Manager sessions' installers (FM23 step 5) are recorded once
/// when a Manager session is launched and read back whenever its credential
/// is minted, signed for its organization: SELECT and INSERT only, no
/// sequence. The session index's entries are the tenant's rows of
/// `conversations` (below; Fleet-Session-Archive.md §4). The chat-platform
/// installs are created by the install callbacks, read by the install routes
/// and the chat-install placement info, and given new metadata or revoked
/// (an UPDATE), in their organization's signed transaction; nothing deletes
/// one, and their inserts need only USAGE on `chat_org_installs_id_seq`. The
/// schema owner reads them through the SELECT-only policy of the webhook
/// install resolvers ([`CHAT_ORG_INSTALLS_OWNER_ACCESS`]).
/// The people's passkeys (APR-AREQ6, the hosted passkey) are registered, read
/// and given a new counter or disabled by the person-passkey routes; nothing
/// deletes one (no DELETE, no sequence).
/// The fleet balance history (FBAL-M4): samples are inserted, read and
/// deleted once rolled up; hourly rollups are upserted and pruned; waste
/// events are recorded once, read and pruned. None has a sequence.
/// The Fleet Balance remedies (FBAL-M4) are inserted, read and advanced,
/// never deleted (no DELETE); their snoozes are upserted (no DELETE) and
/// their standing rules recorded and removed, never rewritten (no UPDATE).
/// None has a sequence.
/// The chat history's sync state ([`ah_local_db::SYNC_STATE_TABLES`], FSA12)
/// is read, written, rewritten and removed by its member alone, in a
/// transaction signed for the organization and the member: all four
/// privileges, no sequence, and the RESTRICTIVE owner policy
/// ([`RelationAccess::member_owner`]). So is the history's content store
/// ([`ah_local_db::HISTORY_CONTENT_TABLES`], FSA12 after SDS3):
/// `history_sync_cursors` with the same owner policy, `conversations` with
/// the owner policy that also admits the tenant's coding sessions
/// (`owner_user_id = '' OR owner_user_id = current_user_id()`,
/// [`ah_local_db::hosted_history_owner_predicate_of`]).
const REAL_HOSTED_SIGNED_REQUEST_TENANT_TABLES: [(&str, &str, &str); 40] = [
    ("binding_budgets", "DELETE,INSERT,SELECT,UPDATE", ""),
    ("chat_accounts", "DELETE,INSERT,SELECT,UPDATE", ""),
    ("chat_backfill_cursors", "DELETE,INSERT,SELECT,UPDATE", ""),
    ("chat_blind_index", "DELETE,INSERT,SELECT", ""),
    ("chat_org_installs", "INSERT,SELECT,UPDATE", "USAGE"),
    ("chat_session_aliases", "DELETE,INSERT,SELECT,UPDATE", ""),
    ("chat_sessions", "DELETE,INSERT,SELECT,UPDATE", ""),
    (
        "chat_sync_account_throttle",
        "DELETE,INSERT,SELECT,UPDATE",
        "",
    ),
    ("chat_sync_accounts", "DELETE,INSERT,SELECT,UPDATE", ""),
    ("chat_sync_conversations", "DELETE,INSERT,SELECT,UPDATE", ""),
    ("chat_sync_listings", "DELETE,INSERT,SELECT,UPDATE", ""),
    ("cloud_image_intents", "SELECT", ""),
    ("conversation_dispatches", "INSERT,SELECT,UPDATE", ""),
    ("conversations", "DELETE,INSERT,SELECT,UPDATE", ""),
    ("drafts", "DELETE,INSERT,SELECT,UPDATE", ""),
    ("events", "SELECT", ""),
    ("execution_contracts", "INSERT,SELECT", ""),
    ("execution_profile_binding_revisions", "INSERT,SELECT", ""),
    ("execution_profile_bindings", "INSERT,SELECT", ""),
    ("execution_profile_revisions", "INSERT,SELECT", ""),
    ("fleet_balance_rollups", "DELETE,INSERT,SELECT,UPDATE", ""),
    ("fleet_balance_samples", "DELETE,INSERT,SELECT", ""),
    ("fleet_balance_waste", "DELETE,INSERT,SELECT", ""),
    ("fleet_remedies", "INSERT,SELECT,UPDATE", ""),
    ("fleet_remedy_rules", "DELETE,INSERT,SELECT", ""),
    ("fleet_remedy_snoozes", "INSERT,SELECT,UPDATE", ""),
    ("fs_snapshots", "DELETE,INSERT,SELECT", "USAGE"),
    ("history_index_segments", "DELETE,INSERT,SELECT", ""),
    ("history_index_words", "DELETE,INSERT,SELECT", ""),
    ("history_sync_cursors", "DELETE,INSERT,SELECT,UPDATE", ""),
    ("image_gc_reconciliation_runs", "SELECT", ""),
    ("imported_sessions", "INSERT,SELECT,UPDATE", ""),
    (
        "inbound_login_mailbox_owners",
        "DELETE,INSERT,SELECT,UPDATE",
        "",
    ),
    ("login_requests", "INSERT,SELECT,UPDATE", "SELECT,USAGE"),
    ("manager_session_installers", "INSERT,SELECT", ""),
    ("org_executor_policies", "SELECT", ""),
    ("person_passkeys", "INSERT,SELECT,UPDATE", ""),
    ("policy_decision_log", "INSERT,SELECT", ""),
    ("session_prompt_snapshots", "INSERT,SELECT", ""),
    ("voice_call_records", "INSERT,SELECT,UPDATE", ""),
];

/// Connections of the real-hosted badge service pool
/// (`AppState::badge_service_pool`). The badge service writes only on a
/// rollup materialization or a forge merge confirmation, each a handful of
/// statements, so a small pool serves it.
const BADGE_SERVICE_POOL_CONNECTIONS: u32 = 4;

/// How often the hub checkpoints its SQLite WAL passively
/// (`Database::spawn_wal_checkpointer`). At production's ingest rate (tens of
/// KB/s) the WAL gains well under a MB between two checkpoints.
const HUB_WAL_CHECKPOINT_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5);

/// Genesis tenant relations that no hosted serving path touches: the
/// base-local `agents` and `runtimes` (SQLite local-mode stores only) and the
/// durable-HA control plane `operations`, `shards`, `org_cell_routes`,
/// `org_cell_route_cache` and `org_cell_route_history` (local daemon and HA
/// harness stores only). ah-migrate converges them to the forced tenant floor
/// with no serving authority (`UNSERVED_TENANT_TABLES` in
/// `crates/ah-migrate/src/lib.rs`): the request role holds no table, column or
/// sequence privilege, neither worker principal holds any, and maintenance
/// keeps only its gated SELECT. The workspace event feed's checkpoints (EP17)
/// are here too: no hosted subscriber runs yet. So are the remote LLM proxy's
/// tokens, device revocations, registrations, usage bindings
/// (`20261118000100_llm_proxy_usage_bindings`) and stored usage records
/// (`20261204001000_llm_proxy_usage_records`): their routes are mounted on
/// the open server only (`handlers::llm_proxy`). So are the claim authority's
/// claims of credential pool members
/// (`20261119000300_credential_pool_claims`), which only the claim owner, a
/// local daemon or the open server, keeps, and the claim log of Claude's
/// banked resets (`20261210160000_claude_reset_claims`), which only the host
/// holding the account's login keeps. So are the account limits
/// dashboard's tables (`20261021000100_account_limits`), which only the local
/// daemon and the open server use. So are the learned prompt-cache lifetime
/// samples (`20261024000600_cache_gap_samples`), which the cache-warmth
/// tracker persists only off the real-hosted plane, and the direct sessions'
/// origins (`20261029000100_direct_sessions`), whose registration route
/// single-user servers alone serve, and so are the deletions of them their
/// origins have not acknowledged (`20261114000200_direct_session_deletions`),
/// which only the server serving the reverse stream keeps. So is the spend
/// ledger
/// (`20261107000500_spend_ledger`), which no hosted path reads or writes
/// yet, and the session handles
/// (`20261107000300_session_handles`), which only SQLite stores claim until
/// Session-Handles milestone M7, with the responsibilities bound to them
/// (`20261129000100_session_responsibilities`), and the recording summaries
/// (`20261111000100_recording_summaries`), which only a single-user server
/// keeps, and the Manager's evaluation records
/// (`20261112000100_manager_item_evaluations`), which only a server with a
/// Manager installed keeps (no real-hosted server installs one yet), the
/// messages agents sent from an agent mailbox
/// (`20261113000100_email_agent_messages`), which only a server polling a
/// mailbox of its own keeps, and the first messages an agent sends to a new
/// address and the addresses a bounce suppressed
/// (`20261113000300_email_first_messages`), the record of each thread an
/// agent conducts with its replies (`20261114000100_email_correspondence`),
/// and the write-gated connector proposals and their effect log
/// (`20261113000900_connector_proposals`), which only a single-operator
/// server keeps (a multi-tenant one answers `404` on every proposal route),
/// and the persisted per-session wait state
/// (`20261120000200_session_wait_state`), which only a single-user server
/// keeps, the cloud-session registry
/// (`20261125000100_cloud_sessions`), whose routes the open server alone
/// mounts, the cloud-session watcher's state
/// (`20261126000100_cloud_session_watch`), which only `ah cloud watch` keeps
/// in a device's own database, the cloud-session launcher's account records
/// and launch log (`20261130000100_cloud_launcher`), shared through the same
/// open-server routes or kept on the device, and the recorded workspace
/// circuit-breaker states
/// (`20261123000100_workspace_breaker_states`), which the dispatch gate
/// writes beside the spend ledger and no hosted path reads or writes yet, and
/// the VCS activity metrics' commit cache and last report
/// (`20261126001300_vcs_activity_metrics`), author registry
/// (`20261127000100_vcs_activity_authors`) and forge import lookups
/// (`20261127000200_vcs_activity_forge_import`), which only a single-tenant daemon
/// or server keeps (a multi-tenant server refuses to run the consumer), and
/// the inbox cursors (`20261202000200_inbox_cursors`), whose routes answer 404
/// on a multi-tenant server, and the session connector records
/// (`20261212090000_session_connector_records`), which only the approved-call
/// executor of connector proposals reads, with their registration tokens
/// (`20261212090100_session_registration_tokens`), whose route answers 404 on
/// a multi-tenant server, and the voice endpoint registry
/// (`20261213150000_voice_endpoints`), whose routes answer 404 on a
/// multi-tenant server, and the Extension setup plans and records
/// (`20261216130000_extension_setup`), whose routes answer 404 there too, and the inbound agent
/// policies and their audit (`20261217100000_inbound_agent_policies`), which no hosted route
/// reads or writes yet. The feed log itself has hosted
/// writers ([`validate_real_hosted_workspace_feed_events_posture`]), and the
/// commit sweep's repository baselines and branch tips are the background
/// login's ([`validate_real_hosted_workspace_feed_sweep_posture`]).
const REAL_HOSTED_UNSERVED_TENANT_TABLES: [&str; 69] = [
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
    "claude_reset_claims",
    "captcha_ledger_spend",
    "captcha_ledger_reservations",
    "captcha_ledger_suspensions",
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
    "session_connector_records",
    "voice_endpoints",
    "extension_setup_plans",
    "extension_setup_records",
    "inbound_agent_policies",
    "inbound_session_audit",
    "session_registration_tokens",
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
];

/// Product relations with no tenant column that no hosted serving path reads
/// or writes (`UNSERVED_TENANTLESS_TABLES` in `crates/ah-migrate/src/lib.rs`):
/// no role but the owner may hold any table or column privilege on them
/// ([`validate_real_hosted_unserved_tenantless_relation`]). The GitHub-Channel
/// webhook delivery claims (FHA-M4) are claimed before any organization is
/// known, so they have no tenant column to floor.
const REAL_HOSTED_UNSERVED_TENANTLESS_TABLES: [&str; 1] = ["chat_webhook_deliveries"];

/// Exact effective request privileges on `share_grants`, sorted and
/// comma-separated. The owner's mint/list/revoke run in the signed tenant
/// transaction; revocation is an UPDATE of `revoked_at` and nothing deletes a
/// grant. Cross-org permalink resolution goes only through the SECURITY
/// DEFINER resolver (`SHARE_GRANTS_REQUEST_PRIVILEGES` and
/// `converge_share_grant_resolver` in `crates/ah-migrate/src/lib.rs`).
const REAL_HOSTED_SHARE_GRANTS_REQUEST_PRIVILEGES: &str = "INSERT,SELECT,UPDATE";

/// Exact effective request privileges on `resource_intents`, sorted and
/// comma-separated. The hosted branch ledger (`TenantResourceIntentStore`)
/// commits, reads, records and terminates its own org's intents in the signed
/// tenant transaction and never deletes one. Its policy is keyed by the
/// nullable `owner_org_id`, the text id has no sequence, and no worker holds
/// anything: the ledger's reaper runs only in the local daemon
/// (`RESOURCE_INTENTS_REQUEST_PRIVILEGES` in `crates/ah-migrate/src/lib.rs`).
const REAL_HOSTED_RESOURCE_INTENTS_REQUEST_PRIVILEGES: &str = "INSERT,SELECT,UPDATE";

/// Exact effective table-level request privileges on `resource_branches` (the
/// ledger's ownership roots), sorted and comma-separated, and the exact
/// column-level ACL, as sorted comma-separated `column:PRIVILEGE` entries,
/// all held directly and without grant option by the request role. The
/// hosted branch ledger and the session-supervision admission create and
/// read their own org's branches and write only `last_seen`; nothing hosted
/// deletes one (a DELETE would cascade into its intents as the table owner).
/// The policy is keyed by the nullable `owner_org_id`, the text id has no
/// sequence, and no worker holds anything
/// (`RESOURCE_BRANCHES_REQUEST_PRIVILEGES` and
/// `RESOURCE_BRANCHES_REQUEST_COLUMN_PRIVILEGES` in
/// `crates/ah-migrate/src/lib.rs`).
const REAL_HOSTED_RESOURCE_BRANCHES_REQUEST_PRIVILEGES: &str = "INSERT,SELECT";
const REAL_HOSTED_RESOURCE_BRANCHES_REQUEST_COLUMN_PRIVILEGES: &str = "last_seen:UPDATE";

/// Exact effective table-level request privileges on `workspaces` (the
/// workspace catalog), sorted and comma-separated, the exact column-level ACL
/// as sorted comma-separated `column:PRIVILEGE` entries, and the request
/// role's privileges on `workspaces_id_seq`, all held directly and without
/// grant option by the request role. Its hosted accessors — the platform
/// team-management workspace list and move, and the product catalog API that
/// creates, registers, enrolls, unenrolls and deletes a workspace — run in the
/// signed org transaction: they read, insert and delete the org's rows, draw
/// ids from the sequence, and write only `team_id` and the enrollment
/// columns; no worker holds anything (`WORKSPACES_REQUEST_PRIVILEGES` and
/// `WORKSPACES_REQUEST_COLUMN_PRIVILEGES` in `crates/ah-migrate/src/lib.rs`).
const REAL_HOSTED_WORKSPACES_REQUEST_PRIVILEGES: &str = "DELETE,INSERT,SELECT";
const REAL_HOSTED_WORKSPACES_REQUEST_COLUMN_PRIVILEGES: &str = "enrolled_at:UPDATE,\
     enrolled_by:UPDATE,enrollment_state:UPDATE,source_kind:UPDATE,source_materializer:UPDATE,\
     source_path:UPDATE,source_repository:UPDATE,source_revision:UPDATE,team_id:UPDATE,\
     unenrolled_at:UPDATE,unenrolled_by:UPDATE";
const REAL_HOSTED_WORKSPACES_REQUEST_SEQUENCE_PRIVILEGES: &str = "USAGE";

/// The SQLite URL of the file the notification store opens, or `None` when the
/// server wires no notification routing (in-memory database, or a PostgreSQL
/// `database_path` outside the single-owner mode).
///
/// Out of line, not inline in [`DefaultServerDependencies::build`]: that
/// function's frame is near the 2 MiB test-thread stack in debug builds, where
/// every temporary of an inline branch costs stack
/// (`issues/2026-10-18-debug-build-tokio-worker-threads-run-server-tasks-near-their-2-mib-stack.org`).
fn notification_store_sqlite_url(
    config: &ServerConfig,
    per_host_database_path: Option<&str>,
) -> Result<Option<String>> {
    Ok(if config.database_path == ":memory:" {
        // In-memory + a separate pool would be a different database
        // (sqlite memory isolation).  Skip notification-routing
        // wiring for the in-memory dev path; tests that exercise it
        // pass a file path.
        None
    } else if config.single_owner_postgres {
        // Single-owner PostgreSQL mode: the routing store is in the hub's
        // PostgreSQL (attached below), while the inbox tables and the
        // agent-notification queue are per-host state in the machine's own
        // SQLite file (`specs/One-Click-Cloud-Launchers.md`, "Single-owner
        // PostgreSQL mode"). A server in this mode with no such file cannot
        // build the store, and answering 503 for a store the operator asked
        // for would hide that, so it is refused.
        let path = per_host_database_path.ok_or_else(|| {
            anyhow::anyhow!(
                "single-owner PostgreSQL mode needs the machine's per-host database path \
                 (DefaultServerDependencies::new_single_owner_postgres), the SQLite file for the notification inbox and queue"
            )
        })?;
        Some(if path.starts_with("sqlite:") {
            path.to_string()
        } else {
            format!("sqlite:{path}")
        })
    } else if config.database_path.starts_with("postgres:")
        || config.database_path.starts_with("postgresql:")
    {
        None
    } else if config.database_path.starts_with("sqlite:") {
        Some(config.database_path.clone())
    } else {
        Some(format!("sqlite:{}", config.database_path))
    })
}

/// Opens the notification-routing store at the per-host SQLite `url`.
///
/// In the single-owner PostgreSQL mode (`single_owner_postgres`) the routing
/// store moves to the hub's PostgreSQL (`hub_database_url`); the per-host file
/// stays the home of the inbox tables and the agent-notification queue. Both
/// steps are part of that mode's contract, so a failure of either is returned
/// as the outer error and stops the server build, never degrading to a store
/// that answers 503. Otherwise a failed open is the inner `Err`, which the
/// caller logs: the notification routes answer 503 until a store is wired.
async fn open_notification_routing_store(
    url: &str,
    single_owner_postgres: bool,
    hub_database_url: &str,
) -> Result<Result<ah_notification_routing::NotificationStore, ah_notification_routing::StoreError>>
{
    // Its pools' page-cache readings, as the hub's own pools'
    // (`ah_local_db::db_status`); installed once, before its pools open.
    ah_notification_routing::store::install_sqlite_pool_observer(
        ah_local_db::db_status::observe_named_sqlite_pool,
    );
    let opened = ah_notification_routing::NotificationStore::open_at_url(url).await;
    if !single_owner_postgres {
        return Ok(opened);
    }
    let store = opened.map_err(|err| {
        anyhow::Error::new(err)
            .context("opening the per-host notification store in single-owner PostgreSQL mode")
    })?;
    let store = store.with_postgres_hub_at_url(hub_database_url).await.with_context(|| {
        format!(
            "opening the routing store in the hub's PostgreSQL database {}",
            crate::config::redact_url_credentials(hub_database_url)
        )
    })?;
    Ok(Ok(store))
}

/// Product request-store adapter for the platform's signed PostgreSQL org
/// context. The signer arrives through typed server configuration and is never
/// rediscovered from environment or process-global state.
#[derive(Debug)]
struct PlatformTenantTransactionContext {
    signer: ah_platform_api::security::OrgContextSigner,
}

#[async_trait]
impl TenantTransactionContext for PlatformTenantTransactionContext {
    async fn establish(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Any>,
        org_id: &str,
    ) -> std::result::Result<(), sqlx::Error> {
        ah_platform_api::security::set_org_context(tx, &self.signer, org_id).await
    }

    /// The member, as the hosted vault signs it (`begin_vault_tx`): the
    /// platform's HMAC-proven user scope, which `current_user_id()` returns
    /// and the owner policies of a member's rows compare with.
    async fn establish_member(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Any>,
        user_id: &str,
    ) -> std::result::Result<(), sqlx::Error> {
        ah_platform_api::security::set_user_context(tx, &self.signer, user_id).await
    }

    /// The vault's membership guard (`ah_vault_sync::auth`): an **active**
    /// `org_members` row in an **active** organization, read inside the
    /// transaction signed for both (`org_members` is forced-RLS). Both ids
    /// are compared as text: `org_members.org_id` is a UUID on PostgreSQL.
    async fn active_member(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Any>,
        org_id: &str,
        user_id: &str,
    ) -> std::result::Result<bool, sqlx::Error> {
        let row = sqlx::query(
            "SELECT 1 FROM org_members om \
               JOIN orgs t ON CAST(t.id AS TEXT) = CAST(om.org_id AS TEXT) \
              WHERE CAST(om.org_id AS TEXT) = $1 AND om.user_id = $2 \
                AND om.status = 'active' AND t.status = 'active' LIMIT 1",
        )
        .bind(org_id)
        .bind(user_id)
        .fetch_optional(tx.as_mut())
        .await?;
        Ok(row.is_some())
    }
}

/// The production adapter that signs a hosted request transaction for an
/// organization and, for the relations whose rows each belong to one member,
/// for the member (`Database::begin_tenant_member_tx`). The real-hosted
/// serving pool is built with it; it is public so the request-login proofs
/// (`tests/chat_history_sync_state_tenant_pg.rs`) drive this exact adapter
/// rather than a copy of it.
pub fn platform_tenant_transaction_context(
    signer: ah_platform_api::security::OrgContextSigner,
) -> Arc<dyn TenantTransactionContext> {
    Arc::new(PlatformTenantTransactionContext { signer })
}

/// Injectable renderer for converting deterministic conversation HTML into PDF bytes.
///
/// Production deployments can wire a headless-browser implementation here.
/// Tests can provide a fake renderer without shelling out to a global command.
#[async_trait]
pub trait ConversationPdfRenderer: Send + Sync {
    async fn render_pdf(&self, html: &str) -> anyhow::Result<Vec<u8>>;
}

/// Cancellation-safe ownership of one complete dormant-resume attempt.
/// Dropping the value releases admission even when the request future is
/// cancelled before allocation or launch completes.
pub struct ResumeTaskReservation {
    release: Option<Box<dyn FnOnce() + Send>>,
}

impl std::fmt::Debug for ResumeTaskReservation {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ResumeTaskReservation")
            .field("active", &self.release.is_some())
            .finish()
    }
}

impl ResumeTaskReservation {
    pub(crate) fn new(release: impl FnOnce() + Send + 'static) -> Self {
        Self {
            release: Some(Box::new(release)),
        }
    }

    pub fn noop() -> Self {
        Self { release: None }
    }
}

impl Drop for ResumeTaskReservation {
    fn drop(&mut self) {
        if let Some(release) = self.release.take() {
            release();
        }
    }
}

/// Determines which side owns dormant-session filesystem materialization.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResumeMaterialization {
    /// The controller resumes its own runtime; the REST server must not inspect
    /// or fork a workspace that may be remote or synthetic.
    ControllerOwned,
    /// The REST server runs the durable local fork/import/launch recipe before
    /// handing the exact launch configuration to the controller.
    LocalFilesystemFork,
}

/// Who runs a session's agent process right now, as far as the controller can
/// see ([`TaskController::agent_process_ownership`], `RAR5` wake-up).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AgentProcessOwnership {
    /// No agent process is attached to the session: a continuation must launch
    /// one.
    NotRunning,
    /// The controller's executor launched the process and can retire it
    /// ([`TaskController::park_task`]).
    DaemonManaged,
    /// A live process the controller did not launch — an `ah agent start` in
    /// the user's terminal, recorded into the daemon — is attached through its
    /// structured-prompt subscriber or recorder control connection. The
    /// controller cannot retire it, so it must not be duplicated: input for the
    /// session is delivered into that process.
    External,
}

/// A runner a restarted daemon adopted (Agent Session Supervision §4 step 3:
/// the recording aggregator validated it against the obligation and its
/// manifest, `RecordingAggregator::admit_runner`), handed to the controller
/// so that it owns the execution again ([`TaskController::adopt_runner`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdoptedRunner {
    /// The runner's PID, the obligation's published `process_id`.
    pub pid: u32,
    /// The runner's start time, its published birth identity.
    pub start_ticks: u64,
    /// The execution epoch the runner was launched under and adopted in.
    pub execution_epoch: u64,
    /// The runner's manifest, at the path the obligation records.
    pub manifest_path: PathBuf,
}

/// A workspace hand-over ([`TaskController::transfer_workspace`]) the
/// controller refused because it would put two sessions in one workspace or
/// leak one: the predecessor already handed its workspace to another
/// continuation, or the receiving session already holds a workspace of its
/// own. The REST layer answers it with `409 Conflict`.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct WorkspaceTransferRefused(pub String);

/// What became of a request to interrupt a session's current turn
/// ([`TaskController::interrupt_turn`]; `specs/REST-Service/API.md`
/// § Interrupt the Current Turn).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnInterrupt {
    /// The interrupt reached the session: its ACP client (which sends the
    /// agent `session/cancel`) or its recorder (which types the agent's
    /// interrupt keys). Not a promise that the agent stopped.
    Taken,
    /// No recorder or ACP client of the session is connected.
    NoRecorder,
    /// The session's agent has no known way to be interrupted.
    NotInterruptible,
}

/// Task control surface that can be injected into handlers
#[async_trait]
pub trait TaskController: Send + Sync {
    /// Declare where dormant-session filesystem materialization is owned.
    /// Remote and synthetic controllers use the controller-owned default;
    /// Agent Harbor's production local executor opts into the fenced fork path.
    fn resume_materialization(&self) -> ResumeMaterialization {
        ResumeMaterialization::ControllerOwned
    }

    /// Stop a running task/session
    async fn stop_task(&self, session_id: &str) -> anyhow::Result<()>;

    /// Pause a running task/session (best-effort; may be a no-op if backend lacks support).
    async fn pause_task(&self, _session_id: &str) -> anyhow::Result<()> {
        Ok(())
    }

    /// Resume a paused task/session (best-effort; may be a no-op if backend lacks support).
    async fn resume_task(&self, _session_id: &str) -> anyhow::Result<()> {
        Ok(())
    }

    /// Park a session until its account's rate/usage limit resets (`RAR5`):
    /// retire its live agent process while keeping its workspace, snapshots
    /// and history, and leave it `Dormant` (`paused`) so the rate-limit
    /// wake-up worker resumes it through the ordinary continuation path.
    /// Returns whether a live process was retired. Controllers that own no
    /// processes have nothing to retire.
    async fn park_task(&self, _session_id: &str) -> anyhow::Result<bool> {
        Ok(false)
    }

    /// Retire the live agent process of a session paused by budget
    /// (`specs/Spend-Circuit-Breakers.md` § "`SessionStatus::PausedByBudget`",
    /// the paused-process retirement): as [`Self::park_task`] retires it,
    /// keeping the session's workspace, snapshots and history, but leaving its
    /// status as it is, so the session stays `paused_by_budget` and an
    /// approval resumes it through the dormant continuation. Returns whether a
    /// live process was retired. Controllers that own no processes have
    /// nothing to retire.
    async fn retire_agent_process(&self, _session_id: &str) -> anyhow::Result<bool> {
        Ok(false)
    }

    /// Who runs `session_id`'s agent process (`RAR5`): the rate-limit wake-up
    /// worker delivers the reset continuation into a live
    /// [`AgentProcessOwnership::External`] process instead of launching a
    /// second one. Controllers that own and observe no processes report
    /// [`AgentProcessOwnership::NotRunning`].
    async fn agent_process_ownership(&self, _session_id: &str) -> AgentProcessOwnership {
        AgentProcessOwnership::NotRunning
    }

    /// How many sessions this controller launched whose agent process it still
    /// runs. The per-user daemon does not idle out while any does, because its
    /// sessions end with it (Auto-Daemonization.md §_Activity and idle
    /// shutdown_). Controllers that own no processes run none.
    async fn running_session_count(&self) -> usize {
        0
    }

    /// Own `runner`, the surviving runner of `session_id` that this daemon
    /// adopted after a restart, as the controller owns a runner it launched:
    /// stop and cancel retire it and join its retirement, pause and resume
    /// require its control link, and its end settles the session (Agent
    /// Session Supervision M4, rehydration). Returns whether the controller
    /// took ownership; controllers that own no processes take none.
    async fn adopt_runner(
        &self,
        _session_id: &str,
        _runner: AdoptedRunner,
    ) -> anyhow::Result<bool> {
        Ok(false)
    }

    /// Reserve the complete dormant-resume recipe before it can allocate a
    /// workspace. Implementations without local allocation may use the no-op
    /// default; the production executor rejects duplicate or already-running
    /// session ids here.
    async fn reserve_resumed_task(
        &self,
        _session_id: &str,
    ) -> anyhow::Result<ResumeTaskReservation> {
        Ok(ResumeTaskReservation::noop())
    }

    /// Launch a fresh process for a dormant-session continuation. Test and
    /// remote controllers may model this with their existing resume boundary;
    /// the production executor consumes the exact forked launch config and
    /// owns the resulting process for its entire lifetime.
    async fn launch_resumed_task(
        &self,
        session_id: &str,
        _launch_config: &ah_core::AgentLaunchConfig,
    ) -> anyhow::Result<()> {
        self.resume_task(session_id).await
    }

    /// Force-cancel a running task/session.
    ///
    /// This is stronger than `stop_task`: implementations should terminate the
    /// underlying runtime and leave durable session history in a cancelled state.
    async fn cancel_task(&self, session_id: &str) -> anyhow::Result<()> {
        self.stop_task(session_id).await
    }

    /// Hand the workspace `from` holds over to `to`, which continues `from`'s
    /// work in it (`workingCopy: "inherit"` on a spawned sub-session).
    ///
    /// After the hand-over, stopping or cancelling `to` releases the workspace
    /// and stopping or cancelling `from` no longer does. Returns whether there
    /// was anything to hand over: a session in the task's shared workspace
    /// holds nothing of its own, and a controller that provisions no
    /// workspaces holds nothing for any session. A workspace is handed over
    /// once; a second hand-over from the same session fails with
    /// [`WorkspaceTransferRefused`].
    async fn transfer_workspace(&self, _from: &str, _to: &str) -> anyhow::Result<bool> {
        Ok(false)
    }

    /// The cleanup handle of the workspace `session_id` holds, when the
    /// controller holds one for it: what a continuation's row is created
    /// with after [`Self::transfer_workspace`] handed it the workspace before
    /// the row existed, so the hand-over survives a server restart.
    async fn held_workspace_cleanup(
        &self,
        _session_id: &str,
    ) -> Option<crate::models::ProvisionedWorkspaceCleanup> {
        None
    }

    /// Inject newline-terminated bytes into a running task's PTY.
    ///
    /// This is the delivery route for a `Live` session with no registered
    /// structured-prompt consumer: [`Self::send_prompt`] is preferred because
    /// its consumer acknowledges a complete frame, but a session whose
    /// launcher never registers one is still reachable through the terminal
    /// that wraps it.
    ///
    /// The transport is byte-level and fire-and-forget, so a successful write
    /// means the bytes reached the terminal, not that the agent consumed them.
    ///
    /// The default errors rather than returning `Ok(())`: a controller with no
    /// terminal must not report a delivery it did not make.
    async fn inject_message(&self, session_id: &str, _message: &str) -> anyhow::Result<()> {
        anyhow::bail!("no terminal transport is available for session {session_id}")
    }

    /// Hand the Manager's answer to the question `session_id`'s recorder
    /// parked (a native TUI session), as `DeliverManagerQuestionAnswer`. The
    /// recorder's question pipe drives it into the agent's question.
    ///
    /// Like [`Self::inject_message`], it is fire-and-forget: success means
    /// the recorder was handed the answer. The default errors: a controller
    /// with no recorder must not report a delivery it did not make.
    async fn deliver_manager_question_answer(
        &self,
        session_id: &str,
        _answer: &str,
    ) -> anyhow::Result<()> {
        anyhow::bail!("no recorder is reachable for session {session_id}")
    }

    /// Deliver a person's answer to the question `session_id`'s recorder has
    /// parked (a native TUI's question, AQA-AREQ1): the recorder's question
    /// pipe recognizes the question on screen, drives `answer` (an option's
    /// label, or the text) into it, marks the session attended and resumes it
    /// as `Human`. A successful return means the recorder received the frame,
    /// not that the agent took the answer.
    ///
    /// The default errors: a controller with no recorder must not report a
    /// delivery it did not make.
    async fn deliver_question_answer(&self, session_id: &str, _answer: &str) -> anyhow::Result<()> {
        anyhow::bail!("no recorder is available to take an answer for session {session_id}")
    }

    /// Hand a person's decision on a request `session_id`'s launcher parked
    /// (a sudo or egress gate) to the session's recorder, which passes it to
    /// the launcher's broker (`specs/Sandboxing/Sudo-Broker.md` § Approval
    /// transport). Only over the recorder's attested control link. A
    /// successful return means the recorder was handed it, not that the
    /// broker resolved the request.
    ///
    /// The default errors: a controller with no recorder must not report a
    /// delivery it did not make.
    async fn deliver_gate_decision(
        &self,
        session_id: &str,
        _decision: ah_core::task_manager_wire::GateDecisionPayload,
    ) -> anyhow::Result<()> {
        anyhow::bail!("no recorder is reachable for session {session_id}")
    }

    /// Interrupt `session_id`'s current turn and keep the session, as "Esc to
    /// interrupt" in the agent's own terminal does
    /// (`specs/REST-Service/API.md` § Interrupt the Current Turn).
    ///
    /// The default reaches nothing: a controller with no recorder must not
    /// report an interrupt it did not deliver.
    async fn interrupt_turn(&self, _session_id: &str) -> TurnInterrupt {
        TurnInterrupt::NoRecorder
    }

    /// Snapshot whether a dedicated structured-prompt consumer is registered.
    /// [`Self::send_prompt`] revalidates this at the write boundary.
    async fn structured_prompt_ready(&self, _session_id: &str) -> bool {
        false
    }

    /// Adopt a structured-prompt subscriber that connected to a listener this
    /// controller does not own — the per-user daemon's recording aggregator —
    /// after its `RegisterPromptSubscriber` opening frame was read there.
    ///
    /// A controller with no prompt registry refuses, so the subscriber learns at
    /// registration that nothing can deliver to it, rather than being
    /// acknowledged and never fed.
    async fn serve_prompt_subscriber(
        &self,
        _stream: ah_core::task_manager_ipc::BoxedIpcStream,
        session_id: String,
    ) -> anyhow::Result<()> {
        anyhow::bail!(
            "this server has no structured-prompt registry, so session {session_id} cannot \
             register a prompt subscriber"
        )
    }

    /// Revoke the current structured-prompt readiness lease. Reconciliation
    /// uses this before a known-not-delivered operation can be retried so a
    /// launcher's stale replay cache cannot acknowledge it without dispatch.
    async fn revoke_structured_prompt(&self, _session_id: &str) -> bool {
        false
    }

    /// Deliver a structured follow-up to a consumer that turns it into a new
    /// agent turn. Recorder/PTY queues are deliberately not a fallback.
    async fn send_prompt(
        &self,
        session_id: &str,
        _message: &str,
    ) -> Result<(), StructuredPromptDeliveryError> {
        Err(StructuredPromptDeliveryError::unavailable(session_id))
    }

    /// Deliver a durable prompt operation. Existing synthetic/test controllers
    /// retain compatibility through `send_prompt`; the production executor
    /// overrides this to carry the stable id through the launcher protocol.
    async fn send_prompt_operation(
        &self,
        session_id: &str,
        _operation_id: &str,
        message: &str,
    ) -> Result<(), StructuredPromptDeliveryError> {
        self.send_prompt(session_id, message).await
    }

    /// Inject raw bytes into the PTY (no newline).
    ///
    /// The default errors, like [`Self::inject_message`]'s: a controller with
    /// no terminal must not report keystrokes it dropped as written.
    async fn inject_bytes(&self, session_id: &str, _bytes: &[u8]) -> anyhow::Result<()> {
        anyhow::bail!("no terminal transport is available for session {session_id}")
    }

    /// Hand a delivered message to the session's recorder to type at the
    /// agent's prompt boundary, and wait for its answer
    /// (`specs/Session-Lifecycle.md` § Unified Delivery). The default has no
    /// such recorder: the caller falls back to the raw terminal write.
    async fn deliver_prompt_at_boundary(
        &self,
        session_id: &str,
        _org_id: &str,
        _operation_id: &str,
        _message: &str,
    ) -> Result<
        crate::boundary_prompts::BoundaryOutcome,
        crate::boundary_prompts::BoundaryUnavailable,
    > {
        Err(crate::boundary_prompts::BoundaryUnavailable::NoRecorder(
            session_id.to_string(),
        ))
    }

    /// The recorder adopted through the daemon's aggregator, writing to it on
    /// `sender`, offered to type delivered prompts at the agent's boundary
    /// (`SessionEventSeqPayload::boundary_prompts_offer`). The default
    /// delivers no prompts, so it ignores the offer.
    async fn recorder_offers_boundary_prompts(
        &self,
        _session_id: &str,
        _sender: &tokio::sync::mpsc::UnboundedSender<TaskManagerMessage>,
    ) {
    }

    /// That recorder answered for a prompt it was handed
    /// (`TaskManagerMessage::PromptDeliveryAck`).
    async fn recorder_prompt_answer(
        &self,
        _session_id: &str,
        _ack: &ah_core::task_manager_wire::PromptDeliveryAckPayload,
    ) {
    }

    /// Ask the runner of `session_id` to prepare an agent upgrade
    /// (`specs/Live-Upgrades.md` § Stop and resume, step 1) over its control
    /// connection. The default errors: a controller with no recorder
    /// connections reaches no runner.
    async fn prepare_upgrade(
        &self,
        session_id: &str,
        _target_agent: &str,
        _target_runner: &str,
    ) -> anyhow::Result<()> {
        anyhow::bail!("no recorder control connection available for session {session_id}")
    }

    /// Resize the running agent's PTY to (cols, rows): an explicit resize from
    /// a client, or the grid this server's terminal viewers settled on
    /// (`crate::terminal_viewers`, specs/WebUI-Terminal-Size.md).
    /// The default errors for backends that do not expose PTY resize.
    async fn inject_resize(&self, session_id: &str, _cols: u16, _rows: u16) -> anyhow::Result<()> {
        anyhow::bail!("no terminal transport is available for session {session_id}")
    }

    /// Adopt the control connection of a PTY recorder that registered on a
    /// listener this controller does not own — the per-user daemon's recording
    /// aggregator, after reading its `RegisterRecorderControl` opener — so
    /// [`Self::inject_message`], [`Self::inject_bytes`] and
    /// [`Self::inject_resize`] reach a CLI-launched session's PTY.
    ///
    /// `claim` is what `ah_core::recorder_control::authorize` made of the
    /// registration — only a process attested to run outside every sandbox
    /// gets one. `sender` carries frames back to the recorder; on success the
    /// accepted verdict has been queued on it ahead of anything else.
    /// `session_socket` is the recorder's follower socket when it serves one.
    /// A live registration is only ever replaced by the same owner
    /// reconnecting, never by another one; a refusal here makes the aggregator
    /// refuse the connection. A controller with no terminal registry refuses.
    async fn attach_recorder_control(
        &self,
        claim: &ah_core::recorder_control::RecorderControlClaim,
        _sender: tokio::sync::mpsc::UnboundedSender<TaskManagerMessage>,
        _session_socket: Option<PathBuf>,
    ) -> Result<(), ah_core::recorder_control::Refusal> {
        Err(ah_core::recorder_control::Refusal::new(format!(
            "this controller cannot adopt the recorder of session {}",
            claim.session_id()
        )))
    }

    /// Undo [`Self::attach_recorder_control`] if `sender` is still the
    /// session's registered recorder.
    async fn detach_recorder_control(
        &self,
        _session_id: &str,
        _sender: &tokio::sync::mpsc::UnboundedSender<TaskManagerMessage>,
    ) {
    }

    /// Fan a recorder's terminal frame (`PtyData`, `PtyResize`, `PtyExit`,
    /// `CommandChunk`) out to the backlog and live receivers
    /// [`Self::subscribe_pty`] serves. Default: discarded, for backends that
    /// expose no PTY stream.
    async fn publish_terminal_frame(&self, _session_id: &str, _frame: TaskManagerMessage) {}

    /// Optional follower session socket path for attaching terminals.
    async fn session_socket_path(&self, _session_id: &str) -> anyhow::Result<Option<PathBuf>> {
        Ok(None)
    }

    /// Subscribe to PTY stream for a session, returning backlog and a live receiver.
    /// Default is unimplemented for backends that do not expose PTY data.
    async fn subscribe_pty(
        &self,
        _session_id: &str,
    ) -> anyhow::Result<(
        Vec<TaskManagerMessage>,
        broadcast::Receiver<TaskManagerMessage>,
    )> {
        Err(anyhow::anyhow!(
            "PTY subscription not supported by this TaskController"
        ))
    }

    /// [`Self::subscribe_pty`] together with the PTY byte offset the backlog
    /// starts at, so `/pty` can serve what precedes it from the session's
    /// `recording.ahr`. The default knows no offsets (`floor: None`).
    async fn subscribe_pty_from_floor(
        &self,
        session_id: &str,
    ) -> anyhow::Result<crate::task_socket::TerminalSubscription> {
        let (backlog, receiver) = self.subscribe_pty(session_id).await?;
        Ok(crate::task_socket::TerminalSubscription {
            floor: None,
            backlog,
            receiver,
        })
    }

    /// [`Self::subscribe_pty_from_floor`] with a screen snapshot of the
    /// session to paint an attaching terminal from
    /// ([`crate::terminal_snapshot`]). The default keeps no terminal model,
    /// so it offers none and the follower is sent the retained frames.
    async fn subscribe_pty_screen(
        &self,
        session_id: &str,
    ) -> anyhow::Result<crate::task_socket::ScreenSubscription> {
        Ok(crate::task_socket::ScreenSubscription {
            snapshot: None,
            offset: None,
            skip: 0,
            raw: self.subscribe_pty_from_floor(session_id).await?,
            size: None,
        })
    }

    /// Forward an answer given on a relayed feedback request to the server
    /// the task was handed off to (`crate::feedback_relay`).
    ///
    /// Only a controller that performs provider-native hand-offs has relayed
    /// requests; any other refuses, which the handler reports as unavailable
    /// rather than recording an answer the agent will never receive.
    async fn respond_to_relayed_feedback(
        &self,
        _relayed: &crate::feedback_relay::RelayedFeedback,
        _request: &ah_rest_api_contract::RespondToFeedbackRequest,
    ) -> Result<
        ah_rest_api_contract::RespondToFeedbackResponse,
        crate::feedback_relay::RemoteFeedbackError,
    > {
        Err(crate::feedback_relay::RemoteFeedbackError::Unavailable(
            "this task controller performs no remote hand-offs".to_string(),
        ))
    }

    /// Read a content file of a relayed feedback request from the server the
    /// task was handed off to. `Ok(None)` when that server has no such file.
    async fn read_relayed_feedback_content(
        &self,
        _relayed: &crate::feedback_relay::RelayedFeedback,
        _path: &str,
    ) -> Result<Option<Vec<u8>>, crate::feedback_relay::RemoteFeedbackError> {
        Err(crate::feedback_relay::RemoteFeedbackError::Unavailable(
            "this task controller performs no remote hand-offs".to_string(),
        ))
    }
}

#[async_trait]
impl TaskController for TaskExecutor {
    fn resume_materialization(&self) -> ResumeMaterialization {
        ResumeMaterialization::LocalFilesystemFork
    }

    async fn stop_task(&self, session_id: &str) -> anyhow::Result<()> {
        self.stop_task(session_id).await?;
        Ok(())
    }

    async fn pause_task(&self, session_id: &str) -> anyhow::Result<()> {
        self.pause_task(session_id).await
    }

    async fn resume_task(&self, session_id: &str) -> anyhow::Result<()> {
        self.resume_task(session_id).await
    }

    async fn park_task(&self, session_id: &str) -> anyhow::Result<bool> {
        self.park_task(session_id).await
    }

    async fn retire_agent_process(&self, session_id: &str) -> anyhow::Result<bool> {
        self.retire_agent_process(session_id).await
    }

    async fn agent_process_ownership(&self, session_id: &str) -> AgentProcessOwnership {
        self.agent_process_ownership(session_id).await
    }

    async fn running_session_count(&self) -> usize {
        self.running_session_count().await
    }

    async fn adopt_runner(&self, session_id: &str, runner: AdoptedRunner) -> anyhow::Result<bool> {
        TaskExecutor::adopt_runner(self, session_id, runner).await
    }

    async fn reserve_resumed_task(
        &self,
        session_id: &str,
    ) -> anyhow::Result<ResumeTaskReservation> {
        self.reserve_resumed_task(session_id).await
    }

    async fn launch_resumed_task(
        &self,
        session_id: &str,
        launch_config: &ah_core::AgentLaunchConfig,
    ) -> anyhow::Result<()> {
        self.launch_resumed_task(session_id, launch_config).await
    }

    async fn cancel_task(&self, session_id: &str) -> anyhow::Result<()> {
        self.cancel_task(session_id).await
    }

    async fn transfer_workspace(&self, from: &str, to: &str) -> anyhow::Result<bool> {
        self.transfer_provisioned_workspace(from, to).await
    }

    async fn held_workspace_cleanup(
        &self,
        session_id: &str,
    ) -> Option<crate::models::ProvisionedWorkspaceCleanup> {
        self.held_provisioned_workspace(session_id).await
    }

    async fn inject_message(&self, session_id: &str, message: &str) -> anyhow::Result<()> {
        self.inject_message(session_id, message).await
    }

    async fn deliver_manager_question_answer(
        &self,
        session_id: &str,
        answer: &str,
    ) -> anyhow::Result<()> {
        TaskExecutor::deliver_manager_question_answer(self, session_id, answer).await
    }

    async fn deliver_question_answer(&self, session_id: &str, answer: &str) -> anyhow::Result<()> {
        TaskExecutor::deliver_question_answer(self, session_id, answer).await
    }

    async fn deliver_gate_decision(
        &self,
        session_id: &str,
        decision: ah_core::task_manager_wire::GateDecisionPayload,
    ) -> anyhow::Result<()> {
        TaskExecutor::deliver_gate_decision(self, session_id, decision).await
    }

    async fn interrupt_turn(&self, session_id: &str) -> TurnInterrupt {
        TaskExecutor::interrupt_turn(self, session_id).await
    }

    async fn structured_prompt_ready(&self, session_id: &str) -> bool {
        self.structured_prompt_ready(session_id).await
    }

    async fn serve_prompt_subscriber(
        &self,
        stream: ah_core::task_manager_ipc::BoxedIpcStream,
        session_id: String,
    ) -> anyhow::Result<()> {
        TaskExecutor::serve_prompt_subscriber(self, stream, session_id).await
    }

    async fn revoke_structured_prompt(&self, session_id: &str) -> bool {
        self.revoke_structured_prompt(session_id).await
    }

    async fn send_prompt(
        &self,
        session_id: &str,
        message: &str,
    ) -> Result<(), StructuredPromptDeliveryError> {
        self.send_prompt(session_id, message).await
    }

    async fn send_prompt_operation(
        &self,
        session_id: &str,
        operation_id: &str,
        message: &str,
    ) -> Result<(), StructuredPromptDeliveryError> {
        self.send_prompt_operation(session_id, operation_id, message).await
    }

    async fn inject_bytes(&self, session_id: &str, bytes: &[u8]) -> anyhow::Result<()> {
        self.inject_bytes(session_id, bytes).await
    }

    async fn deliver_prompt_at_boundary(
        &self,
        session_id: &str,
        org_id: &str,
        operation_id: &str,
        message: &str,
    ) -> Result<
        crate::boundary_prompts::BoundaryOutcome,
        crate::boundary_prompts::BoundaryUnavailable,
    > {
        TaskExecutor::deliver_prompt_at_boundary(self, session_id, org_id, operation_id, message)
            .await
    }

    async fn recorder_offers_boundary_prompts(
        &self,
        session_id: &str,
        sender: &tokio::sync::mpsc::UnboundedSender<TaskManagerMessage>,
    ) {
        TaskExecutor::recorder_offers_boundary_prompts(self, session_id, sender);
    }

    async fn recorder_prompt_answer(
        &self,
        session_id: &str,
        ack: &ah_core::task_manager_wire::PromptDeliveryAckPayload,
    ) {
        TaskExecutor::recorder_prompt_answer(self, session_id, ack);
    }

    async fn inject_resize(&self, session_id: &str, cols: u16, rows: u16) -> anyhow::Result<()> {
        self.inject_resize(session_id, cols, rows).await
    }

    async fn prepare_upgrade(
        &self,
        session_id: &str,
        target_agent: &str,
        target_runner: &str,
    ) -> anyhow::Result<()> {
        TaskExecutor::prepare_upgrade(self, session_id, target_agent, target_runner).await
    }

    async fn session_socket_path(&self, session_id: &str) -> anyhow::Result<Option<PathBuf>> {
        Ok(TaskExecutor::session_socket_path(self, session_id).await)
    }

    async fn attach_recorder_control(
        &self,
        claim: &ah_core::recorder_control::RecorderControlClaim,
        sender: tokio::sync::mpsc::UnboundedSender<TaskManagerMessage>,
        session_socket: Option<PathBuf>,
    ) -> Result<(), ah_core::recorder_control::Refusal> {
        TaskExecutor::attach_recorder_control(self, claim, sender, session_socket).await
    }

    async fn detach_recorder_control(
        &self,
        session_id: &str,
        sender: &tokio::sync::mpsc::UnboundedSender<TaskManagerMessage>,
    ) {
        TaskExecutor::detach_recorder_control(self, session_id, sender).await;
    }

    async fn publish_terminal_frame(&self, session_id: &str, frame: TaskManagerMessage) {
        TaskExecutor::publish_terminal_frame(self, session_id, frame).await;
    }

    async fn subscribe_pty(
        &self,
        session_id: &str,
    ) -> anyhow::Result<(
        Vec<TaskManagerMessage>,
        broadcast::Receiver<TaskManagerMessage>,
    )> {
        TaskExecutor::subscribe_pty(self, session_id).await
    }

    async fn subscribe_pty_from_floor(
        &self,
        session_id: &str,
    ) -> anyhow::Result<crate::task_socket::TerminalSubscription> {
        Ok(TaskExecutor::subscribe_pty_from_floor(self, session_id).await)
    }

    async fn subscribe_pty_screen(
        &self,
        session_id: &str,
    ) -> anyhow::Result<crate::task_socket::ScreenSubscription> {
        Ok(TaskExecutor::subscribe_pty_screen(self, session_id).await)
    }

    async fn respond_to_relayed_feedback(
        &self,
        relayed: &crate::feedback_relay::RelayedFeedback,
        request: &ah_rest_api_contract::RespondToFeedbackRequest,
    ) -> Result<
        ah_rest_api_contract::RespondToFeedbackResponse,
        crate::feedback_relay::RemoteFeedbackError,
    > {
        TaskExecutor::respond_to_relayed_feedback(self, relayed, request).await
    }

    async fn read_relayed_feedback_content(
        &self,
        relayed: &crate::feedback_relay::RelayedFeedback,
        path: &str,
    ) -> Result<Option<Vec<u8>>, crate::feedback_relay::RemoteFeedbackError> {
        TaskExecutor::read_relayed_feedback_content(self, relayed, path).await
    }
}

/// Default dependency builder that mirrors the legacy in-process setup
pub struct DefaultServerDependencies {
    state: AppState,
    background_abort_handles: Vec<tokio::task::AbortHandle>,
}

// Audited relations reached by the tenant-global loops already ported to the
// restricted worker connection in this slice. This is deliberately not a
// claim that every product supervisor has been ported; the remaining global
// supervisors are tracked as a production-readiness blocker.
const REAL_HOSTED_PORTED_WORKER_RLS_TABLES: &[&str] =
    ah_platform_api::schema::OPTIONAL_WORKER_CROSS_ORG_RLS_TABLES;

// These worker-consumed relations are intentionally not direct org-RLS roots:
// they are keyed through an already-authorized session/agent or are immutable
// recording indexes. They still require concrete worker grants and existence.
const REAL_HOSTED_PORTED_WORKER_NON_RLS_TABLES: &[&str] =
    ah_platform_api::schema::OPTIONAL_WORKER_DIRECT_TABLES;

type HostedSessionDeliveryPosture = (bool, bool, bool, bool, bool, bool, bool, bool);

/// The product delivery role is a deliberately narrow child of the pinned
/// platform worker. Reject arbitrary inherited authority. PostgreSQL 16 may
/// retain one inert creator edge (`ADMIN`, but neither `INHERIT` nor `SET`),
/// granted by a bootstrap superuser; that edge conveys no serving authority
/// and is required by a constrained creator to administer the role. No other
/// role may assume or inherit the delivery identity.
async fn validate_real_hosted_delivery_worker_role(
    pool: &sqlx::AnyPool,
    platform_worker_role: &str,
    delivery_worker_role: &str,
) -> Result<()> {
    let safe: bool = sqlx::query_scalar(
        "SELECT role.rolcanlogin AND NOT role.rolsuper AND NOT role.rolbypassrls \
                AND NOT role.rolcreatedb AND NOT role.rolcreaterole \
                AND role.rolinherit AND NOT role.rolreplication \
                AND (SELECT COUNT(*) FROM pg_catalog.pg_auth_members membership \
                     WHERE membership.member = role.oid) = 1 \
                AND EXISTS ( \
                  SELECT 1 FROM pg_catalog.pg_auth_members membership \
                  JOIN pg_catalog.pg_roles parent ON parent.oid = membership.roleid \
                  WHERE membership.member = role.oid AND parent.rolname = $2 \
                    AND NOT membership.admin_option \
                    AND membership.inherit_option AND membership.set_option) \
                AND ( \
                  NOT EXISTS (SELECT 1 FROM pg_catalog.pg_auth_members membership \
                              WHERE membership.roleid = role.oid) \
                  OR ( \
                    (SELECT COUNT(*) FROM pg_catalog.pg_auth_members membership \
                     WHERE membership.roleid = role.oid) = 1 \
                    AND EXISTS ( \
                      SELECT 1 FROM pg_catalog.pg_auth_members membership \
                      JOIN pg_catalog.pg_roles grantor ON grantor.oid = membership.grantor \
                      WHERE membership.roleid = role.oid \
                        AND membership.admin_option \
                        AND NOT membership.inherit_option \
                        AND NOT membership.set_option \
                        AND grantor.rolsuper))) \
         FROM pg_catalog.pg_roles role WHERE role.rolname = $1",
    )
    .bind(delivery_worker_role)
    .bind(platform_worker_role)
    .fetch_optional(pool)
    .await
    .context("inspect durable-delivery worker role posture")?
    .unwrap_or(false);
    if !safe {
        anyhow::bail!(
            "real-hosted durable-delivery worker role has unsafe attributes or memberships; refusing production startup"
        );
    }
    Ok(())
}

/// One SELECT-only policy scoped to the product background login, as the
/// catalog must hold it.
struct WorkerPolicy<'a> {
    name: &'a str,
    /// The `USING` expression as PostgreSQL deparses it.
    using: &'a str,
}

/// The exact hosted posture of a relation that request traffic owns in signed
/// tenant transactions and whose cross-organization background reads, if
/// any, go through SELECT-only policies scoped to the product background
/// login: `task_operations`, `task_wait_events`, `workflow_runs` and
/// `workflow_node_instances` (Graph-Workflows).
struct WorkerReachedRelation<'a> {
    table: &'a str,
    /// The request role's exact effective table privileges, sorted.
    request_privileges: &'a str,
    /// The policies scoped to the background login, beyond the tenant floor.
    /// Empty when no background pass reads the relation.
    worker_policies: &'a [WorkerPolicy<'a>],
    /// The only columns the background login may SELECT, by a column-level
    /// grant (it holds no table-wide privilege). Empty when no background pass
    /// reads the relation.
    worker_columns: &'a [&'a str],
}

/// `task_operations` (Graph-Workflows GW1/GW2): the orphan sweep reads
/// operations past `pending`; the progress driver's scan lists unsettled
/// operations. Both only read; every write the driver makes runs on the
/// request login, signed for the operation's organization.
const TASK_OPERATIONS_WORKER_POLICIES: [WorkerPolicy<'static>; 2] = [
    WorkerPolicy {
        name: ah_local_db::HOSTED_SWEEP_POLICY,
        using: "status <> 'pending'::text",
    },
    WorkerPolicy {
        name: ah_local_db::HOSTED_PROGRESS_POLICY,
        using: "status = ANY (ARRAY['pending'::text, 'running'::text])",
    },
];

/// `workflow_runs` (Graph-Workflows GW4): the progress driver's run scan
/// lists runs that are running or blocked, and only reads; every write the
/// driver makes runs on the request login, signed for the run's organization.
const WORKFLOW_RUNS_WORKER_POLICIES: [WorkerPolicy<'static>; 1] = [WorkerPolicy {
    name: ah_local_db::HOSTED_RUN_PROGRESS_POLICY,
    using: "status = ANY (ARRAY['running'::text, 'blocked'::text])",
}];

/// Every table privilege `has_table_privilege` knows, in sorted order.
const TABLE_PRIVILEGES: &str = "'DELETE', 'INSERT', 'REFERENCES', 'SELECT', 'TRIGGER', 'TRUNCATE', \
     'UPDATE'";

/// Assert `task_operations` carries exactly the posture `ah-migrate`
/// converges ([`TASK_OPERATIONS_WORKER_POLICIES`]).
async fn validate_real_hosted_task_operations_posture(
    pool: &sqlx::AnyPool,
    names: &ah_platform_api::schema::PgNames,
    delivery_worker_role: &str,
) -> Result<()> {
    validate_real_hosted_worker_reached_relation(
        pool,
        names,
        delivery_worker_role,
        &WorkerReachedRelation {
            table: "task_operations",
            request_privileges: "INSERT,SELECT,UPDATE",
            worker_policies: &TASK_OPERATIONS_WORKER_POLICIES,
            worker_columns: &ah_local_db::HOSTED_BACKGROUND_OPERATION_COLUMNS,
        },
    )
    .await
}

/// Assert `task_wait_events` (Graph-Workflows GW2) carries exactly the
/// posture `ah-migrate` converges: request traffic — the progress driver's
/// consumes included, which run signed for the wait's organization — holds
/// SELECT/INSERT/UPDATE/DELETE, and no worker holds anything.
async fn validate_real_hosted_task_wait_events_posture(
    pool: &sqlx::AnyPool,
    names: &ah_platform_api::schema::PgNames,
    delivery_worker_role: &str,
) -> Result<()> {
    validate_real_hosted_worker_reached_relation(
        pool,
        names,
        delivery_worker_role,
        &WorkerReachedRelation {
            table: "task_wait_events",
            request_privileges: "DELETE,INSERT,SELECT,UPDATE",
            worker_policies: &[],
            worker_columns: &[],
        },
    )
    .await
}

/// Assert `workflow_runs` (Graph-Workflows GW4) carries exactly the posture
/// `ah-migrate` converges: request SELECT/INSERT/UPDATE, and on the background
/// login only the run scan's SELECT policy and its column grant
/// ([`WORKFLOW_RUNS_WORKER_POLICIES`],
/// [`ah_local_db::HOSTED_BACKGROUND_RUN_COLUMNS`]).
async fn validate_real_hosted_workflow_runs_posture(
    pool: &sqlx::AnyPool,
    names: &ah_platform_api::schema::PgNames,
    delivery_worker_role: &str,
) -> Result<()> {
    validate_real_hosted_worker_reached_relation(
        pool,
        names,
        delivery_worker_role,
        &WorkerReachedRelation {
            table: "workflow_runs",
            request_privileges: "INSERT,SELECT,UPDATE",
            worker_policies: &WORKFLOW_RUNS_WORKER_POLICIES,
            worker_columns: &ah_local_db::HOSTED_BACKGROUND_RUN_COLUMNS,
        },
    )
    .await
}

/// Assert `workflow_node_instances` (Graph-Workflows GW4) carries exactly the
/// posture `ah-migrate` converges: request SELECT/INSERT/UPDATE — the
/// progress driver's run steps included, which run signed for the run's
/// organization — and nothing for any worker.
async fn validate_real_hosted_workflow_node_instances_posture(
    pool: &sqlx::AnyPool,
    names: &ah_platform_api::schema::PgNames,
    delivery_worker_role: &str,
) -> Result<()> {
    validate_real_hosted_worker_reached_relation(
        pool,
        names,
        delivery_worker_role,
        &WorkerReachedRelation {
            table: "workflow_node_instances",
            request_privileges: "INSERT,SELECT,UPDATE",
            worker_policies: &[],
            worker_columns: &[],
        },
    )
    .await
}

/// Assert a [`WorkerReachedRelation`] carries exactly the posture `ah-migrate`
/// converges, and refuse production startup otherwise:
///
/// - ENABLE and FORCE row-level security, and an owner that is no serving
///   principal;
/// - exactly the tenant floor's two policies (the PUBLIC signed-org
///   `ah_tenant_isolation`, the gated SELECT-only `ah_maintenance_read`) plus
///   exactly the listed background-login policies, each permissive,
///   SELECT-only, scoped to that login alone, with its exact expression;
/// - the request role's exact effective table privileges; the background
///   login no table-wide privilege at all, a SELECT of exactly the listed
///   columns (none when it has no policies), and no column privilege to
///   write; maintenance SELECT only; the platform worker nothing;
/// - in the direct ACLs (table and column), no grantee beyond those, no grant
///   option, and no column grant but the background login's SELECT of the
///   listed columns.
///
/// A wider policy, a write policy, or any write authority for a worker
/// refuses startup: the background login would then reach rows or writes the
/// progress driver's scan and the orphan sweep have no reason to.
async fn validate_real_hosted_worker_reached_relation(
    pool: &sqlx::AnyPool,
    names: &ah_platform_api::schema::PgNames,
    delivery_worker_role: &str,
    relation: &WorkerReachedRelation<'_>,
) -> Result<()> {
    let table = relation.table;
    let refuse = |detail: String| -> anyhow::Error {
        anyhow::anyhow!(
            "real-hosted `{table}` posture is unsafe ({detail}); refusing production startup"
        )
    };
    let flags: Option<(bool, bool, String)> = sqlx::query_as(
        "SELECT relation.relrowsecurity, relation.relforcerowsecurity, \
                relation_owner.rolname::text \
         FROM pg_catalog.pg_class relation \
         JOIN pg_catalog.pg_namespace namespace ON namespace.oid = relation.relnamespace \
         JOIN pg_catalog.pg_roles relation_owner ON relation_owner.oid = relation.relowner \
         WHERE namespace.nspname = 'public' AND relation.relname = $1 \
           AND relation.relkind IN ('r', 'p')",
    )
    .bind(table)
    .fetch_optional(pool)
    .await
    .with_context(|| format!("inspect {table} hosted posture"))?;
    let Some((rls, forced, owner)) = flags else {
        anyhow::bail!("real-hosted `{table}` is absent; refusing production startup");
    };
    if !(rls && forced) {
        return Err(refuse(format!("rls={rls}, forced={forced}")));
    }
    let serving = [
        names.request.as_str(),
        delivery_worker_role,
        names.maintenance.as_str(),
        names.worker.as_str(),
    ];
    if serving.contains(&owner.as_str()) {
        return Err(refuse(format!("owned by serving principal {owner}")));
    }

    // Policies.
    let policies: Vec<(String, String, bool, String, String, Option<String>)> = sqlx::query_as(
        "SELECT policy.polname::text, policy.polcmd::text, policy.polpermissive, \
                COALESCE((SELECT string_agg(CASE WHEN member = 0 THEN 'PUBLIC' \
                                            ELSE pg_catalog.pg_get_userbyid(member)::text END, \
                                            ',' ORDER BY 1) \
                          FROM unnest(policy.polroles) member), ''), \
                COALESCE(pg_get_expr(policy.polqual, policy.polrelid), ''), \
                pg_get_expr(policy.polwithcheck, policy.polrelid) \
         FROM pg_catalog.pg_policy policy \
         WHERE policy.polrelid = ('public.' || $1)::regclass \
         ORDER BY policy.polname",
    )
    .bind(table)
    .fetch_all(pool)
    .await
    .with_context(|| format!("inspect {table} policies"))?;
    let tenant_qual = [
        format!("org_id::text={}.current_org_id", names.sec_schema),
        format!("org_id={}.current_org_id", names.sec_schema),
    ];
    let mut expected: Vec<(String, String, String, String, Option<String>)> = vec![
        (
            "ah_tenant_isolation".to_string(),
            "*".to_string(),
            "PUBLIC".to_string(),
            String::new(),
            None,
        ),
        (
            "ah_maintenance_read".to_string(),
            "r".to_string(),
            names.maintenance.clone(),
            normalize_owner_policy_expression(
                "current_setting('ah.maintenance'::text, true) = 'on'::text",
            ),
            None,
        ),
    ];
    for policy in relation.worker_policies {
        expected.push((
            policy.name.to_string(),
            "r".to_string(),
            delivery_worker_role.to_string(),
            normalize_owner_policy_expression(policy.using),
            None,
        ));
    }
    if policies.len() != expected.len() {
        return Err(refuse(format!(
            "{} policies, expected exactly {}",
            policies.len(),
            expected.len()
        )));
    }
    for (name, command, roles, using, with_check) in &expected {
        let Some((_, held_command, permissive, held_roles, held_using, held_with_check)) =
            policies.iter().find(|policy| &policy.0 == name)
        else {
            return Err(refuse(format!("policy {name} is missing")));
        };
        let held_using = normalize_owner_policy_expression(held_using);
        let held_with_check = held_with_check.as_deref().map(normalize_owner_policy_expression);
        let expressions_match = if name == "ah_tenant_isolation" {
            tenant_qual.contains(&held_using)
                && held_with_check.as_ref().is_some_and(|check| tenant_qual.contains(check))
        } else {
            &held_using == using && &held_with_check == with_check
        };
        if held_command != command || !permissive || held_roles != roles || !expressions_match {
            return Err(refuse(format!(
                "policy {name} is {held_command} for {held_roles} using {held_using} with check \
                 {held_with_check:?}"
            )));
        }
    }

    // Effective privileges.
    let effective = |role: &str| {
        let role = role.to_string();
        async move {
            let held: String = sqlx::query_scalar(&format!(
                "SELECT COALESCE((SELECT string_agg(privilege, ',' ORDER BY privilege) \
                   FROM unnest(ARRAY[{TABLE_PRIVILEGES}]) privilege \
                   WHERE has_table_privilege($1, ('public.' || $2)::regclass, privilege)), '')"
            ))
            .bind(&role)
            .bind(table)
            .fetch_one(pool)
            .await
            .with_context(|| format!("inspect {role}'s privileges on {table}"))?;
            anyhow::Ok(held)
        }
    };
    for (role, wanted) in [
        (names.request.as_str(), relation.request_privileges),
        (delivery_worker_role, ""),
        (names.maintenance.as_str(), "SELECT"),
        (names.worker.as_str(), ""),
    ] {
        let held = effective(role).await?;
        if held != wanted {
            return Err(refuse(format!(
                "{role} holds [{held}], expected [{wanted}]"
            )));
        }
    }
    let worker_columns: String = sqlx::query_scalar(
        "SELECT COALESCE(string_agg(attribute.attname::text, ',' ORDER BY attribute.attname), '') \
         FROM pg_catalog.pg_attribute attribute \
         WHERE attribute.attrelid = ('public.' || $2)::regclass \
           AND attribute.attnum > 0 AND NOT attribute.attisdropped \
           AND (has_column_privilege($1, attribute.attrelid, attribute.attnum, 'UPDATE') \
                OR has_column_privilege($1, attribute.attrelid, attribute.attnum, 'INSERT'))",
    )
    .bind(delivery_worker_role)
    .bind(table)
    .fetch_one(pool)
    .await
    .with_context(|| format!("inspect the background login's column grants on {table}"))?;
    if !worker_columns.is_empty() {
        return Err(refuse(format!(
            "{delivery_worker_role} may write [{worker_columns}], expected no column"
        )));
    }
    let worker_readable: String = sqlx::query_scalar(
        "SELECT COALESCE(string_agg(attribute.attname::text, ',' ORDER BY attribute.attname), '') \
         FROM pg_catalog.pg_attribute attribute \
         WHERE attribute.attrelid = ('public.' || $2)::regclass \
           AND attribute.attnum > 0 AND NOT attribute.attisdropped \
           AND has_column_privilege($1, attribute.attrelid, attribute.attnum, 'SELECT')",
    )
    .bind(delivery_worker_role)
    .bind(table)
    .fetch_one(pool)
    .await
    .with_context(|| format!("inspect the background login's readable columns of {table}"))?;
    let mut wanted_readable: Vec<&str> = relation.worker_columns.to_vec();
    wanted_readable.sort_unstable();
    let wanted_readable = wanted_readable.join(",");
    if worker_readable != wanted_readable {
        return Err(refuse(format!(
            "{delivery_worker_role} may read [{worker_readable}], expected [{wanted_readable}]"
        )));
    }

    // Direct ACLs: table, then columns.
    let table_acl: Vec<(String, String, bool)> = sqlx::query_as(
        "SELECT COALESCE(pg_catalog.pg_get_userbyid(NULLIF(privilege.grantee, 0))::text, \
                         'PUBLIC'), \
                privilege.privilege_type::text, privilege.is_grantable \
         FROM pg_catalog.pg_class relation \
         CROSS JOIN LATERAL aclexplode(COALESCE( \
           relation.relacl, acldefault('r', relation.relowner))) privilege \
         WHERE relation.oid = ('public.' || $1)::regclass \
           AND privilege.grantee <> relation.relowner",
    )
    .bind(table)
    .fetch_all(pool)
    .await
    .with_context(|| format!("inspect {table} table ACL"))?;
    for (grantee, privilege, grantable) in &table_acl {
        let allowed = (grantee == &names.request
            && relation.request_privileges.split(',').any(|wanted| wanted == privilege))
            || (grantee == &names.maintenance && privilege == "SELECT");
        if *grantable || !allowed {
            return Err(refuse(format!(
                "direct grant of {privilege} to {grantee} (grantable={grantable})"
            )));
        }
    }
    let column_acl: Vec<(String, String, String, bool)> = sqlx::query_as(
        "SELECT attribute.attname::text, \
                COALESCE(pg_catalog.pg_get_userbyid(NULLIF(privilege.grantee, 0))::text, \
                         'PUBLIC'), \
                privilege.privilege_type::text, privilege.is_grantable \
         FROM pg_catalog.pg_attribute attribute \
         JOIN pg_catalog.pg_class relation ON relation.oid = attribute.attrelid \
         CROSS JOIN LATERAL aclexplode(attribute.attacl) privilege \
         WHERE attribute.attrelid = ('public.' || $1)::regclass \
           AND privilege.grantee <> relation.relowner",
    )
    .bind(table)
    .fetch_all(pool)
    .await
    .with_context(|| format!("inspect {table} column ACL"))?;
    // Only the background login's SELECT of its listed columns; that each
    // listed column is readable was checked above.
    if let Some((column, grantee, privilege, grantable)) =
        column_acl.iter().find(|(column, grantee, privilege, grantable)| {
            !(grantee == delivery_worker_role
                && privilege == "SELECT"
                && !*grantable
                && relation.worker_columns.contains(&column.as_str()))
        })
    {
        return Err(refuse(format!(
            "direct column grant of {privilege}({column}) to {grantee} (grantable={grantable})"
        )));
    }
    Ok(())
}

/// Assert `workspace_feed_events` (the workspace event log, EP17) carries
/// exactly the posture `ah-migrate` converges: forced RLS; exactly the tenant
/// floor's two policies plus the product background login's
/// `ah_session_delivery_worker` policy (all commands, constant `true`);
/// request SELECT/INSERT and nothing else; the background login SELECT/INSERT
/// and nothing else; maintenance SELECT; the platform worker nothing; no other
/// grantee and no grant option. The session producer appends from both
/// logins and nothing rewrites the log, so an UPDATE or DELETE for either, or
/// any authority for the platform worker, refuses startup.
async fn validate_real_hosted_workspace_feed_events_posture(
    pool: &sqlx::AnyPool,
    names: &ah_platform_api::schema::PgNames,
    delivery_worker_role: &str,
) -> Result<()> {
    // The same eight checks, in the same order, as the delivery journal's.
    let posture: Option<HostedSessionDeliveryPosture> = sqlx::query_as(
        "SELECT relation.relrowsecurity, relation.relforcerowsecurity, \
           relation_owner.rolname NOT IN ($2, $3, $5, $6), \
           EXISTS (SELECT 1 FROM pg_catalog.pg_policy policy \
             WHERE policy.polrelid = relation.oid \
               AND policy.polname = 'ah_tenant_isolation' \
               AND policy.polcmd = '*' AND policy.polpermissive \
               AND policy.polroles = '{0}'::oid[] \
               AND translate(pg_get_expr(policy.polqual, policy.polrelid), ' ()', '') \
                   IN (format('org_id::text=%s.current_org_id', $4), \
                       format('org_id=%s.current_org_id', $4)) \
               AND translate(pg_get_expr(policy.polwithcheck, policy.polrelid), ' ()', '') \
                   IN (format('org_id::text=%s.current_org_id', $4), \
                       format('org_id=%s.current_org_id', $4))), \
           EXISTS (SELECT 1 FROM pg_catalog.pg_policy policy \
             WHERE policy.polrelid = relation.oid \
               AND policy.polname = 'ah_session_delivery_worker' \
               AND policy.polcmd = '*' AND policy.polpermissive \
               AND policy.polroles = ARRAY[($3::name)::regrole::oid] \
               AND COALESCE(pg_get_expr(policy.polqual, policy.polrelid), '') \
                   IN ('true', '(true)') \
               AND COALESCE(pg_get_expr(policy.polwithcheck, policy.polrelid), '') \
                   IN ('true', '(true)')), \
           EXISTS (SELECT 1 FROM pg_catalog.pg_policy policy \
             WHERE policy.polrelid = relation.oid \
               AND policy.polname = 'ah_maintenance_read' \
               AND policy.polcmd = 'r' AND policy.polpermissive \
               AND policy.polroles = ARRAY[($5::name)::regrole::oid] \
               AND translate(pg_get_expr(policy.polqual, policy.polrelid), ' ()', '') \
                   = 'current_setting''ah.maintenance''::text,true=''on''::text'), \
           (SELECT COUNT(*) = 3 FROM pg_catalog.pg_policy policy \
             WHERE policy.polrelid = relation.oid), \
           has_table_privilege($2, relation.oid, 'SELECT') \
             AND has_table_privilege($2, relation.oid, 'INSERT') \
             AND NOT has_table_privilege($2, relation.oid, 'UPDATE') \
             AND NOT has_table_privilege($2, relation.oid, 'DELETE') \
             AND NOT has_table_privilege($2, relation.oid, 'TRUNCATE') \
             AND NOT has_table_privilege($2, relation.oid, 'REFERENCES') \
             AND NOT has_table_privilege($2, relation.oid, 'TRIGGER') \
             AND has_table_privilege($3, relation.oid, 'SELECT') \
             AND has_table_privilege($3, relation.oid, 'INSERT') \
             AND NOT has_table_privilege($3, relation.oid, 'UPDATE') \
             AND NOT has_table_privilege($3, relation.oid, 'DELETE') \
             AND NOT has_table_privilege($3, relation.oid, 'TRUNCATE') \
             AND NOT has_table_privilege($3, relation.oid, 'REFERENCES') \
             AND NOT has_table_privilege($3, relation.oid, 'TRIGGER') \
             AND has_table_privilege($5, relation.oid, 'SELECT') \
             AND NOT has_table_privilege($5, relation.oid, 'INSERT') \
             AND NOT has_table_privilege($5, relation.oid, 'UPDATE') \
             AND NOT has_table_privilege($5, relation.oid, 'DELETE') \
             AND NOT has_table_privilege($5, relation.oid, 'TRUNCATE') \
             AND NOT has_table_privilege($5, relation.oid, 'REFERENCES') \
             AND NOT has_table_privilege($5, relation.oid, 'TRIGGER') \
             AND NOT has_table_privilege($6, relation.oid, 'SELECT') \
             AND NOT has_table_privilege($6, relation.oid, 'INSERT') \
             AND NOT has_table_privilege($6, relation.oid, 'UPDATE') \
             AND NOT has_table_privilege($6, relation.oid, 'DELETE') \
             AND NOT has_table_privilege($6, relation.oid, 'TRUNCATE') \
             AND NOT has_any_column_privilege($6, relation.oid, \
                                              'SELECT, INSERT, UPDATE, REFERENCES') \
             AND NOT EXISTS ( \
               SELECT 1 FROM aclexplode(COALESCE( \
                 relation.relacl, acldefault('r', relation.relowner))) privilege \
               WHERE privilege.grantee <> relation.relowner \
                 AND (privilege.grantee NOT IN ( \
                        ($2::name)::regrole::oid, \
                        ($3::name)::regrole::oid, \
                        ($5::name)::regrole::oid) \
                      OR privilege.is_grantable)) \
         FROM pg_catalog.pg_class relation \
         JOIN pg_catalog.pg_namespace namespace ON namespace.oid = relation.relnamespace \
         JOIN pg_catalog.pg_roles relation_owner ON relation_owner.oid = relation.relowner \
         WHERE namespace.nspname = $1 AND relation.relname = 'workspace_feed_events' \
           AND relation.relkind IN ('r', 'p')",
    )
    .bind("public")
    .bind(&names.request)
    .bind(delivery_worker_role)
    .bind(&names.sec_schema)
    .bind(&names.maintenance)
    .bind(&names.worker)
    .fetch_optional(pool)
    .await
    .context("inspect workspace_feed_events hosted posture")?;
    let Some((
        rls,
        forced,
        owner_safe,
        tenant_policy,
        worker_policy,
        maintenance_policy,
        exact_policy_set,
        grants,
    )) = posture
    else {
        anyhow::bail!("real-hosted `workspace_feed_events` is absent; refusing production startup");
    };
    if !(rls
        && forced
        && owner_safe
        && tenant_policy
        && worker_policy
        && maintenance_policy
        && exact_policy_set
        && grants)
    {
        anyhow::bail!(
            "real-hosted `workspace_feed_events` posture is unsafe \
             (rls={rls}, forced={forced}, owner_safe={owner_safe}, \
              tenant_policy={tenant_policy}, worker_policy={worker_policy}, \
              maintenance_policy={maintenance_policy}, \
              exact_policy_set={exact_policy_set}, grants={grants}); \
             refusing production startup"
        );
    }
    Ok(())
}

/// The commit sweep's tables and the exact effective privileges the product
/// background login holds on each, sorted and comma-separated
/// (`WORKSPACE_FEED_SWEEP_PRIVILEGES` in `crates/ah-migrate/src/lib.rs`).
const REAL_HOSTED_WORKSPACE_FEED_SWEEP_TABLES: [(&str, &str); 2] = [
    ("workspace_feed_repositories", "INSERT,SELECT"),
    ("workspace_feed_refs", "DELETE,INSERT,SELECT,UPDATE"),
];

/// The repository state fetcher's model tables (RSF-M1, migrations
/// `20261120000400_repository_fetcher` and
/// `20261121000100_repository_fetcher_interests_keeps`) and the exact effective privileges
/// the product background login holds on each
/// (`REPOSITORY_FETCHER_PRIVILEGES` in `crates/ah-migrate/src/lib.rs`). They
/// take the same posture as the commit sweep's tables, checked by the same
/// function: the fetcher is background work, and no request path reads or
/// writes its model.
const REAL_HOSTED_REPOSITORY_FETCHER_TABLES: [(&str, &str); 5] = [
    ("repository_remotes", "DELETE,INSERT,SELECT,UPDATE"),
    ("repository_remote_branches", "DELETE,INSERT,SELECT,UPDATE"),
    ("repository_checkout_remotes", "DELETE,INSERT,SELECT,UPDATE"),
    (
        "repository_fetcher_interests",
        "DELETE,INSERT,SELECT,UPDATE",
    ),
    ("repository_fetcher_keeps", "DELETE,INSERT,SELECT,UPDATE"),
];

/// Assert the workspace feed's commit-sweep tables (EP17;
/// [`REAL_HOSTED_WORKSPACE_FEED_SWEEP_TABLES`]) and the repository fetcher's
/// model tables ([`REAL_HOSTED_REPOSITORY_FETCHER_TABLES`]) carry exactly the posture
/// `ah-migrate` converges: forced RLS; exactly the tenant floor's two policies
/// plus the product background login's `ah_session_delivery_worker` policy
/// (all commands, constant `true`); the background login exactly the table's
/// privileges; maintenance SELECT; the request login and the platform worker
/// nothing; no other grantee, no grant option and no column privilege. The
/// sweep is the tables' only hosted accessor, so any request authority, or a
/// background privilege beyond the sweep's statements, refuses startup.
async fn validate_real_hosted_workspace_feed_sweep_posture(
    pool: &sqlx::AnyPool,
    names: &ah_platform_api::schema::PgNames,
    delivery_worker_role: &str,
) -> Result<()> {
    for (table, delivery_privileges) in REAL_HOSTED_WORKSPACE_FEED_SWEEP_TABLES
        .into_iter()
        .chain(REAL_HOSTED_REPOSITORY_FETCHER_TABLES)
    {
        // The same eight checks, in the same order, as the feed log's.
        let posture: Option<HostedSessionDeliveryPosture> = sqlx::query_as(
            "SELECT relation.relrowsecurity, relation.relforcerowsecurity, \
               relation_owner.rolname NOT IN ($2, $3, $5, $6), \
               EXISTS (SELECT 1 FROM pg_catalog.pg_policy policy \
                 WHERE policy.polrelid = relation.oid \
                   AND policy.polname = 'ah_tenant_isolation' \
                   AND policy.polcmd = '*' AND policy.polpermissive \
                   AND policy.polroles = '{0}'::oid[] \
                   AND translate(pg_get_expr(policy.polqual, policy.polrelid), ' ()', '') \
                       IN (format('org_id::text=%s.current_org_id', $4), \
                           format('org_id=%s.current_org_id', $4)) \
                   AND translate(pg_get_expr(policy.polwithcheck, policy.polrelid), ' ()', '') \
                       IN (format('org_id::text=%s.current_org_id', $4), \
                           format('org_id=%s.current_org_id', $4))), \
               EXISTS (SELECT 1 FROM pg_catalog.pg_policy policy \
                 WHERE policy.polrelid = relation.oid \
                   AND policy.polname = 'ah_session_delivery_worker' \
                   AND policy.polcmd = '*' AND policy.polpermissive \
                   AND policy.polroles = ARRAY[($3::name)::regrole::oid] \
                   AND COALESCE(pg_get_expr(policy.polqual, policy.polrelid), '') \
                       IN ('true', '(true)') \
                   AND COALESCE(pg_get_expr(policy.polwithcheck, policy.polrelid), '') \
                       IN ('true', '(true)')), \
               EXISTS (SELECT 1 FROM pg_catalog.pg_policy policy \
                 WHERE policy.polrelid = relation.oid \
                   AND policy.polname = 'ah_maintenance_read' \
                   AND policy.polcmd = 'r' AND policy.polpermissive \
                   AND policy.polroles = ARRAY[($5::name)::regrole::oid] \
                   AND translate(pg_get_expr(policy.polqual, policy.polrelid), ' ()', '') \
                       = 'current_setting''ah.maintenance''::text,true=''on''::text'), \
               (SELECT COUNT(*) = 3 FROM pg_catalog.pg_policy policy \
                 WHERE policy.polrelid = relation.oid), \
               NOT has_table_privilege($2, relation.oid, \
                 'SELECT, INSERT, UPDATE, DELETE, TRUNCATE, REFERENCES, TRIGGER') \
                 AND COALESCE((SELECT string_agg(privilege, ',' ORDER BY privilege) \
                   FROM unnest(ARRAY['SELECT', 'INSERT', 'UPDATE', 'DELETE', 'TRUNCATE', \
                                     'REFERENCES', 'TRIGGER']) privilege \
                   WHERE has_table_privilege($3, relation.oid, privilege)), '') = $8 \
                 AND COALESCE((SELECT string_agg(privilege, ',' ORDER BY privilege) \
                   FROM unnest(ARRAY['SELECT', 'INSERT', 'UPDATE', 'DELETE', 'TRUNCATE', \
                                     'REFERENCES', 'TRIGGER']) privilege \
                   WHERE has_table_privilege($5, relation.oid, privilege)), '') = 'SELECT' \
                 AND NOT has_table_privilege($6, relation.oid, \
                   'SELECT, INSERT, UPDATE, DELETE, TRUNCATE, REFERENCES, TRIGGER') \
                 AND NOT has_any_column_privilege($2, relation.oid, \
                                                  'SELECT, INSERT, UPDATE, REFERENCES') \
                 AND NOT has_any_column_privilege($6, relation.oid, \
                                                  'SELECT, INSERT, UPDATE, REFERENCES') \
                 AND NOT EXISTS ( \
                   SELECT 1 FROM aclexplode(COALESCE( \
                     relation.relacl, acldefault('r', relation.relowner))) privilege \
                   WHERE privilege.grantee <> relation.relowner \
                     AND (privilege.grantee NOT IN ( \
                            ($3::name)::regrole::oid, \
                            ($5::name)::regrole::oid) \
                          OR privilege.is_grantable)) \
                 AND NOT EXISTS (SELECT 1 \
                   FROM pg_catalog.pg_attribute attribute \
                   CROSS JOIN LATERAL aclexplode(attribute.attacl) privilege \
                   WHERE attribute.attrelid = relation.oid \
                     AND privilege.grantee <> relation.relowner) \
             FROM pg_catalog.pg_class relation \
             JOIN pg_catalog.pg_namespace namespace ON namespace.oid = relation.relnamespace \
             JOIN pg_catalog.pg_roles relation_owner ON relation_owner.oid = relation.relowner \
             WHERE namespace.nspname = $1 AND relation.relname = $7 \
               AND relation.relkind IN ('r', 'p')",
        )
        .bind("public")
        .bind(&names.request)
        .bind(delivery_worker_role)
        .bind(&names.sec_schema)
        .bind(&names.maintenance)
        .bind(&names.worker)
        .bind(table)
        .bind(delivery_privileges)
        .fetch_optional(pool)
        .await
        .with_context(|| format!("inspect {table} hosted posture"))?;
        let Some((
            rls,
            forced,
            owner_safe,
            tenant_policy,
            worker_policy,
            maintenance_policy,
            exact_policy_set,
            grants,
        )) = posture
        else {
            anyhow::bail!("real-hosted `{table}` is absent; refusing production startup");
        };
        if !(rls
            && forced
            && owner_safe
            && tenant_policy
            && worker_policy
            && maintenance_policy
            && exact_policy_set
            && grants)
        {
            anyhow::bail!(
                "real-hosted `{table}` posture is unsafe \
                 (rls={rls}, forced={forced}, owner_safe={owner_safe}, \
                  tenant_policy={tenant_policy}, worker_policy={worker_policy}, \
                  maintenance_policy={maintenance_policy}, \
                  exact_policy_set={exact_policy_set}, grants={grants}); \
                 refusing production startup"
            );
        }
    }
    Ok(())
}

/// Product-owned durable inbox added after the pinned platform registry.
/// Until the platform submodule advances, the product boot path must validate
/// this relation explicitly so a dropped policy cannot evade the otherwise
/// authoritative hosted catalog assertion. The same applies to the other
/// relations whose forced-RLS posture product convergence owns: the delivery
/// sources, the approval audit table and the session-supervision ledgers.
async fn validate_real_hosted_session_delivery_posture(
    pool: &sqlx::AnyPool,
    names: &ah_platform_api::schema::PgNames,
    delivery_worker_role: &str,
) -> Result<()> {
    let posture: Option<HostedSessionDeliveryPosture> = sqlx::query_as(
        "SELECT relation.relrowsecurity, relation.relforcerowsecurity, \
                relation_owner.rolname NOT IN ($2, $3), \
                EXISTS (SELECT 1 FROM pg_catalog.pg_policy policy \
                  WHERE policy.polrelid = relation.oid \
                    AND policy.polname = 'ah_tenant_isolation' \
                    AND policy.polcmd = '*' AND policy.polpermissive \
                    AND policy.polroles = '{0}'::oid[] \
                    AND translate(pg_get_expr(policy.polqual, policy.polrelid), ' ()', '') \
                        IN (format('org_id::text=%s.current_org_id', $4), \
                            format('org_id=%s.current_org_id', $4)) \
                    AND translate(pg_get_expr(policy.polwithcheck, policy.polrelid), ' ()', '') \
                        IN (format('org_id::text=%s.current_org_id', $4), \
                            format('org_id=%s.current_org_id', $4))), \
                EXISTS (SELECT 1 FROM pg_catalog.pg_policy policy \
                  WHERE policy.polrelid = relation.oid \
                    AND policy.polname = 'ah_worker_cross_org' \
                    AND policy.polcmd = '*' AND policy.polpermissive \
                    AND policy.polroles = ARRAY[($3::name)::regrole::oid] \
                    AND COALESCE(pg_get_expr(policy.polqual, policy.polrelid), '') IN ('true', '(true)') \
                    AND COALESCE(pg_get_expr(policy.polwithcheck, policy.polrelid), '') IN ('true', '(true)')), \
                EXISTS (SELECT 1 FROM pg_catalog.pg_policy policy \
                  WHERE policy.polrelid = relation.oid \
                    AND policy.polname = 'ah_maintenance_read' \
                    AND policy.polcmd = 'r' AND policy.polpermissive \
                    AND policy.polroles = ARRAY[($5::name)::regrole::oid] \
                    AND translate(pg_get_expr(policy.polqual, policy.polrelid), ' ()', '') \
                        = 'current_setting''ah.maintenance''::text,true=''on''::text'), \
                (SELECT COUNT(*) = 3 FROM pg_catalog.pg_policy policy \
                  WHERE policy.polrelid = relation.oid), \
                has_table_privilege($2, relation.oid, 'SELECT') \
                  AND has_table_privilege($2, relation.oid, 'INSERT') \
                  AND has_table_privilege($2, relation.oid, 'UPDATE') \
                  AND NOT has_table_privilege($2, relation.oid, 'DELETE') \
                  AND has_table_privilege($3, relation.oid, 'SELECT') \
                  AND has_table_privilege($3, relation.oid, 'UPDATE') \
                  AND NOT has_table_privilege($3, relation.oid, 'INSERT') \
                  AND NOT has_table_privilege($3, relation.oid, 'DELETE') \
                  AND NOT has_table_privilege($2, relation.oid, 'TRUNCATE') \
                  AND NOT has_table_privilege($2, relation.oid, 'REFERENCES') \
                  AND NOT has_table_privilege($2, relation.oid, 'TRIGGER') \
                  AND NOT has_table_privilege($3, relation.oid, 'TRUNCATE') \
                  AND NOT has_table_privilege($3, relation.oid, 'REFERENCES') \
                  AND NOT has_table_privilege($3, relation.oid, 'TRIGGER') \
                  AND has_table_privilege($5, relation.oid, 'SELECT') \
                  AND NOT has_table_privilege($5, relation.oid, 'INSERT') \
                  AND NOT has_table_privilege($5, relation.oid, 'UPDATE') \
                  AND NOT has_table_privilege($5, relation.oid, 'DELETE') \
                  AND NOT has_table_privilege($5, relation.oid, 'TRUNCATE') \
                  AND NOT has_table_privilege($5, relation.oid, 'REFERENCES') \
                  AND NOT has_table_privilege($5, relation.oid, 'TRIGGER') \
                  AND NOT has_table_privilege($6, relation.oid, 'SELECT') \
                  AND NOT has_table_privilege($6, relation.oid, 'INSERT') \
                  AND NOT has_table_privilege($6, relation.oid, 'UPDATE') \
                  AND NOT has_table_privilege($6, relation.oid, 'DELETE') \
                  AND NOT EXISTS ( \
                    SELECT 1 \
                    FROM aclexplode(COALESCE( \
                      relation.relacl, acldefault('r', relation.relowner))) privilege \
                    WHERE privilege.grantee <> relation.relowner \
                      AND (privilege.grantee NOT IN ( \
                             ($2::name)::regrole::oid, \
                             ($3::name)::regrole::oid, \
                             ($5::name)::regrole::oid) \
                           OR privilege.is_grantable)) \
         FROM pg_catalog.pg_class relation \
         JOIN pg_catalog.pg_namespace namespace ON namespace.oid = relation.relnamespace \
         JOIN pg_catalog.pg_roles relation_owner ON relation_owner.oid = relation.relowner \
         WHERE namespace.nspname = $1 \
           AND relation.relname = 'session_delivery_operations' \
           AND relation.relkind IN ('r', 'p')",
    )
    .bind("public")
    .bind(&names.request)
    .bind(delivery_worker_role)
    .bind(&names.sec_schema)
    .bind(&names.maintenance)
    .bind(&names.worker)
    .fetch_optional(pool)
    .await
    .context("inspect durable session-delivery hosted posture")?;
    let Some((
        rls,
        forced,
        owner_safe,
        tenant_policy,
        worker_policy,
        maintenance_policy,
        exact_policy_set,
        grants,
    )) = posture
    else {
        anyhow::bail!(
            "real-hosted durable session-delivery table is absent; refusing production startup"
        );
    };
    if !(rls
        && forced
        && owner_safe
        && tenant_policy
        && worker_policy
        && maintenance_policy
        && exact_policy_set
        && grants)
    {
        anyhow::bail!(
            "real-hosted durable session-delivery posture is unsafe \
             (rls={rls}, forced={forced}, owner_safe={owner_safe}, \
              tenant_policy={tenant_policy}, worker_policy={worker_policy}, \
              maintenance_policy={maintenance_policy}, \
              exact_policy_set={exact_policy_set}, grants={grants}); \
             refusing production startup"
        );
    }
    for source_table in ["session_suggestions", "feedback_requests"] {
        let source_safe: Option<(bool, bool, bool, bool, bool, bool, bool)> = sqlx::query_as(
            "SELECT relation.relrowsecurity, relation.relforcerowsecurity, \
               relation_owner.rolname NOT IN ($2, $3, $5, $6), \
               EXISTS (SELECT 1 FROM pg_catalog.pg_policy policy \
                 WHERE policy.polrelid = relation.oid \
                   AND policy.polname = 'ah_tenant_isolation' \
                   AND policy.polcmd = '*' AND policy.polpermissive \
                   AND policy.polroles = '{0}'::oid[] \
                   AND translate(pg_get_expr(policy.polqual, policy.polrelid), ' ()', '') \
                       IN (format('org_id::text=%s.current_org_id', $4), \
                           format('org_id=%s.current_org_id', $4)) \
                   AND translate(pg_get_expr(policy.polwithcheck, policy.polrelid), ' ()', '') \
                       IN (format('org_id::text=%s.current_org_id', $4), \
                           format('org_id=%s.current_org_id', $4))), \
               EXISTS (SELECT 1 FROM pg_catalog.pg_policy policy \
                 WHERE policy.polrelid = relation.oid \
                   AND policy.polname = 'ah_session_delivery_worker' \
                   AND policy.polcmd = '*' AND policy.polpermissive \
                   AND policy.polroles = ARRAY[($3::name)::regrole::oid] \
                   AND COALESCE(pg_get_expr(policy.polqual, policy.polrelid), '') IN ('true', '(true)') \
                   AND COALESCE(pg_get_expr(policy.polwithcheck, policy.polrelid), '') IN ('true', '(true)')), \
               EXISTS (SELECT 1 FROM pg_catalog.pg_policy policy \
                 WHERE policy.polrelid = relation.oid \
                   AND policy.polname = 'ah_maintenance_read' \
                   AND policy.polcmd = 'r' AND policy.polpermissive \
                   AND policy.polroles = ARRAY[($5::name)::regrole::oid] \
                   AND translate(pg_get_expr(policy.polqual, policy.polrelid), ' ()', '') \
                       = 'current_setting''ah.maintenance''::text,true=''on''::text'), \
               (SELECT COUNT(*) = 3 FROM pg_catalog.pg_policy policy \
                 WHERE policy.polrelid = relation.oid), \
               has_table_privilege($2, relation.oid, 'SELECT') \
                 AND has_table_privilege($2, relation.oid, 'INSERT') \
                 AND has_table_privilege($2, relation.oid, 'UPDATE') \
                 AND has_table_privilege($2, relation.oid, 'DELETE') \
                 AND has_table_privilege($3, relation.oid, 'SELECT') \
                 AND has_table_privilege($3, relation.oid, 'UPDATE') \
                 AND NOT has_table_privilege($3, relation.oid, 'INSERT') \
                 AND NOT has_table_privilege($3, relation.oid, 'DELETE') \
                 AND NOT has_table_privilege($2, relation.oid, 'TRUNCATE') \
                 AND NOT has_table_privilege($2, relation.oid, 'REFERENCES') \
                 AND NOT has_table_privilege($2, relation.oid, 'TRIGGER') \
                 AND NOT has_table_privilege($3, relation.oid, 'TRUNCATE') \
                 AND NOT has_table_privilege($3, relation.oid, 'REFERENCES') \
                 AND NOT has_table_privilege($3, relation.oid, 'TRIGGER') \
                 AND has_table_privilege($5, relation.oid, 'SELECT') \
                 AND NOT has_table_privilege($5, relation.oid, 'INSERT') \
                 AND NOT has_table_privilege($5, relation.oid, 'UPDATE') \
                 AND NOT has_table_privilege($5, relation.oid, 'DELETE') \
                 AND NOT has_table_privilege($6, relation.oid, 'SELECT') \
                 AND NOT has_table_privilege($6, relation.oid, 'INSERT') \
                 AND NOT has_table_privilege($6, relation.oid, 'UPDATE') \
                 AND NOT has_table_privilege($6, relation.oid, 'DELETE') \
                 AND NOT EXISTS ( \
                   SELECT 1 FROM aclexplode(COALESCE( \
                     relation.relacl, acldefault('r', relation.relowner))) privilege \
                   WHERE privilege.grantee <> relation.relowner \
                     AND (privilege.grantee NOT IN ( \
                            ($2::name)::regrole::oid, \
                            ($3::name)::regrole::oid, \
                            ($5::name)::regrole::oid) \
                          OR privilege.is_grantable)) \
             FROM pg_catalog.pg_class relation \
             JOIN pg_catalog.pg_namespace namespace ON namespace.oid = relation.relnamespace \
             JOIN pg_catalog.pg_roles relation_owner ON relation_owner.oid = relation.relowner \
             WHERE namespace.nspname = 'public' AND relation.relname = $1 \
               AND relation.relkind IN ('r', 'p')",
        )
        .bind(source_table)
        .bind(&names.request)
        .bind(delivery_worker_role)
        .bind(&names.sec_schema)
        .bind(&names.maintenance)
        .bind(&names.worker)
        .fetch_optional(pool)
        .await
        .with_context(|| format!("inspect durable delivery source posture for {source_table}"))?;
        if !matches!(
            source_safe,
            Some((true, true, true, true, true, true, true))
        ) {
            anyhow::bail!(
                "real-hosted durable delivery source `{source_table}` lacks exact forced-RLS policies/grants; refusing production startup"
            );
        }
    }

    // Finalizing a suggestion writes its approval audit in the same database
    // transaction. Keep this authority write-only and specific to the direct
    // delivery login; the inherited platform worker must not gain it.
    let audit_safe: Option<AuditTablePosture> = sqlx::query_as(
        "SELECT relation.relrowsecurity, relation.relforcerowsecurity, \
           relation_owner.rolname NOT IN ($2, $3, $5, $6), \
           (SELECT COUNT(*) = 3 FROM pg_catalog.pg_policy policy \
              WHERE policy.polrelid = relation.oid) \
             AND EXISTS (SELECT 1 FROM pg_catalog.pg_policy policy \
               WHERE policy.polrelid = relation.oid \
                 AND policy.polname = 'ah_tenant_isolation' \
                 AND policy.polcmd = '*' AND policy.polpermissive \
                 AND policy.polroles = '{0}'::oid[] \
                 AND translate(pg_get_expr(policy.polqual, policy.polrelid), ' ()', '') \
                     IN (format('org_id::text=%s.current_org_id', $4), \
                         format('org_id=%s.current_org_id', $4)) \
                 AND translate(pg_get_expr(policy.polwithcheck, policy.polrelid), ' ()', '') \
                     IN (format('org_id::text=%s.current_org_id', $4), \
                         format('org_id=%s.current_org_id', $4))) \
             AND EXISTS (SELECT 1 FROM pg_catalog.pg_policy policy \
               WHERE policy.polrelid = relation.oid \
                 AND policy.polname = 'ah_maintenance_read' \
                 AND policy.polcmd = 'r' AND policy.polpermissive \
                 AND policy.polroles = ARRAY[($5::name)::regrole::oid] \
                 AND translate(pg_get_expr(policy.polqual, policy.polrelid), ' ()', '') \
                     = 'current_setting''ah.maintenance''::text,true=''on''::text' \
                 AND policy.polwithcheck IS NULL) \
             AND EXISTS (SELECT 1 FROM pg_catalog.pg_policy policy \
               WHERE policy.polrelid = relation.oid \
                 AND policy.polname = 'ah_session_delivery_worker' \
                 AND policy.polcmd = 'a' AND policy.polpermissive \
                 AND policy.polroles = ARRAY[($3::name)::regrole::oid] \
                 AND policy.polqual IS NULL \
                 AND COALESCE(pg_get_expr(policy.polwithcheck, policy.polrelid), '') \
                     IN ('true', '(true)')), \
           has_table_privilege($2, relation.oid, 'SELECT') \
             AND has_table_privilege($2, relation.oid, 'INSERT') \
             AND has_table_privilege($2, relation.oid, 'UPDATE') \
             AND has_table_privilege($2, relation.oid, 'DELETE') \
             AND NOT has_table_privilege($2, relation.oid, 'TRUNCATE') \
             AND NOT has_table_privilege($2, relation.oid, 'REFERENCES') \
             AND NOT has_table_privilege($2, relation.oid, 'TRIGGER') \
             AND has_table_privilege($5, relation.oid, 'SELECT') \
             AND NOT has_table_privilege($5, relation.oid, 'INSERT') \
             AND NOT has_table_privilege($5, relation.oid, 'UPDATE') \
             AND NOT has_table_privilege($5, relation.oid, 'DELETE') \
             AND has_table_privilege($3, relation.oid, 'INSERT') \
             AND NOT has_table_privilege($3, relation.oid, 'SELECT') \
             AND NOT has_table_privilege($3, relation.oid, 'UPDATE') \
             AND NOT has_table_privilege($3, relation.oid, 'DELETE') \
             AND NOT has_table_privilege($3, relation.oid, 'TRUNCATE') \
             AND NOT has_table_privilege($3, relation.oid, 'REFERENCES') \
             AND NOT has_table_privilege($3, relation.oid, 'TRIGGER') \
             AND NOT has_table_privilege($6, relation.oid, 'SELECT') \
             AND NOT has_table_privilege($6, relation.oid, 'INSERT') \
             AND NOT has_table_privilege($6, relation.oid, 'UPDATE') \
             AND NOT has_table_privilege($6, relation.oid, 'DELETE'), \
           (SELECT COUNT(*) = 6 \
              FROM aclexplode(COALESCE( \
                relation.relacl, acldefault('r', relation.relowner))) privilege \
              WHERE privilege.grantee <> relation.relowner) \
             AND NOT EXISTS (SELECT 1 \
               FROM aclexplode(COALESCE( \
                 relation.relacl, acldefault('r', relation.relowner))) privilege \
               WHERE privilege.grantee <> relation.relowner \
                 AND (privilege.grantee NOT IN (($2::name)::regrole::oid, \
                                                ($3::name)::regrole::oid, \
                                                ($5::name)::regrole::oid) \
                      OR privilege.is_grantable)), \
           COALESCE(has_sequence_privilege( \
             $2, pg_get_serial_sequence('public.audit_events', 'id'), 'USAGE'), FALSE) \
             AND COALESCE(has_sequence_privilege( \
               $2, pg_get_serial_sequence('public.audit_events', 'id'), 'SELECT'), FALSE) \
             AND NOT COALESCE(has_sequence_privilege( \
               $2, pg_get_serial_sequence('public.audit_events', 'id'), 'UPDATE'), FALSE) \
             AND COALESCE(has_sequence_privilege( \
               $3, pg_get_serial_sequence('public.audit_events', 'id'), 'USAGE'), FALSE) \
             AND NOT COALESCE(has_sequence_privilege( \
               $3, pg_get_serial_sequence('public.audit_events', 'id'), 'SELECT'), FALSE) \
             AND NOT COALESCE(has_sequence_privilege( \
               $3, pg_get_serial_sequence('public.audit_events', 'id'), 'UPDATE'), FALSE) \
             AND NOT COALESCE(has_sequence_privilege( \
               $5, pg_get_serial_sequence('public.audit_events', 'id'), 'USAGE'), FALSE) \
             AND NOT COALESCE(has_sequence_privilege( \
               $6, pg_get_serial_sequence('public.audit_events', 'id'), 'USAGE'), FALSE), \
           (SELECT COUNT(*) = 3 \
              FROM pg_catalog.pg_class sequence \
              CROSS JOIN LATERAL aclexplode(COALESCE( \
                sequence.relacl, acldefault('S', sequence.relowner))) privilege \
              WHERE sequence.oid = pg_get_serial_sequence( \
                      'public.audit_events', 'id')::regclass \
                AND privilege.grantee <> sequence.relowner) \
             AND NOT EXISTS (SELECT 1 \
               FROM pg_catalog.pg_class sequence \
               CROSS JOIN LATERAL aclexplode(COALESCE( \
                 sequence.relacl, acldefault('S', sequence.relowner))) privilege \
               WHERE sequence.oid = pg_get_serial_sequence( \
                       'public.audit_events', 'id')::regclass \
                 AND privilege.grantee <> sequence.relowner \
                 AND (privilege.grantee NOT IN (($2::name)::regrole::oid, \
                                                ($3::name)::regrole::oid) \
                      OR privilege.is_grantable)) \
         FROM pg_catalog.pg_class relation \
         JOIN pg_catalog.pg_namespace namespace ON namespace.oid = relation.relnamespace \
         JOIN pg_catalog.pg_roles relation_owner ON relation_owner.oid = relation.relowner \
         WHERE namespace.nspname = $1 AND relation.relname = 'audit_events' \
           AND relation.relkind IN ('r', 'p')",
    )
    .bind("public")
    .bind(&names.request)
    .bind(delivery_worker_role)
    .bind(&names.sec_schema)
    .bind(&names.maintenance)
    .bind(&names.worker)
    .fetch_optional(pool)
    .await
    .context("inspect durable suggestion-audit worker posture")?;
    if !matches!(
        audit_safe,
        Some((true, true, true, true, true, true, true, true))
    ) {
        anyhow::bail!(
            "real-hosted durable suggestion-audit relation lacks exact write-only worker authority; refusing production startup"
        );
    }

    // Session-supervision ledgers (Agent Session Supervision §§3, 11) are
    // converged by ah-migrate to the forced tenant floor with request-only
    // runtime authority: exactly the signed-org `ah_tenant_isolation` policy
    // and the gated, SELECT-only `ah_maintenance_read` policy; request
    // SELECT/INSERT/UPDATE (never DELETE); maintenance SELECT; and no authority
    // for either worker principal. Nothing else asserts this at boot, so a
    // ledger drifting back to unforced or widened access must refuse startup
    // here rather than serve cross-tenant supervision state.
    for ledger_table in ah_local_db::HOSTED_SESSION_SUPERVISION_LEDGER_TABLES {
        let ledger: Option<SessionSupervisionLedgerPosture> = sqlx::query_as(
            "SELECT relation.relrowsecurity, relation.relforcerowsecurity, \
               relation_owner.rolname NOT IN ($2, $3, $5, $6), \
               EXISTS (SELECT 1 FROM pg_catalog.pg_policy policy \
                 WHERE policy.polrelid = relation.oid \
                   AND policy.polname = 'ah_tenant_isolation' \
                   AND policy.polcmd = '*' AND policy.polpermissive \
                   AND policy.polroles = '{0}'::oid[] \
                   AND translate(pg_get_expr(policy.polqual, policy.polrelid), ' ()', '') \
                       IN (format('org_id::text=%s.current_org_id', $4), \
                           format('org_id=%s.current_org_id', $4)) \
                   AND translate(pg_get_expr(policy.polwithcheck, policy.polrelid), ' ()', '') \
                       IN (format('org_id::text=%s.current_org_id', $4), \
                           format('org_id=%s.current_org_id', $4))), \
               EXISTS (SELECT 1 FROM pg_catalog.pg_policy policy \
                 WHERE policy.polrelid = relation.oid \
                   AND policy.polname = 'ah_maintenance_read' \
                   AND policy.polcmd = 'r' AND policy.polpermissive \
                   AND policy.polroles = ARRAY[($5::name)::regrole::oid] \
                   AND translate(pg_get_expr(policy.polqual, policy.polrelid), ' ()', '') \
                       = 'current_setting''ah.maintenance''::text,true=''on''::text' \
                   AND policy.polwithcheck IS NULL), \
               (SELECT COUNT(*) = 2 FROM pg_catalog.pg_policy policy \
                 WHERE policy.polrelid = relation.oid), \
               has_table_privilege($2, relation.oid, 'SELECT') \
                 AND has_table_privilege($2, relation.oid, 'INSERT') \
                 AND has_table_privilege($2, relation.oid, 'UPDATE') \
                 AND NOT has_table_privilege($2, relation.oid, 'DELETE') \
                 AND NOT has_table_privilege($2, relation.oid, 'TRUNCATE') \
                 AND NOT has_table_privilege($2, relation.oid, 'REFERENCES') \
                 AND NOT has_table_privilege($2, relation.oid, 'TRIGGER') \
                 AND has_table_privilege($5, relation.oid, 'SELECT') \
                 AND NOT has_table_privilege($5, relation.oid, 'INSERT') \
                 AND NOT has_table_privilege($5, relation.oid, 'UPDATE') \
                 AND NOT has_table_privilege($5, relation.oid, 'DELETE') \
                 AND NOT has_table_privilege($5, relation.oid, 'TRUNCATE') \
                 AND NOT has_table_privilege($5, relation.oid, 'REFERENCES') \
                 AND NOT has_table_privilege($5, relation.oid, 'TRIGGER') \
                 AND NOT has_table_privilege($3, relation.oid, 'SELECT') \
                 AND NOT has_table_privilege($3, relation.oid, 'INSERT') \
                 AND NOT has_table_privilege($3, relation.oid, 'UPDATE') \
                 AND NOT has_table_privilege($3, relation.oid, 'DELETE') \
                 AND NOT has_table_privilege($3, relation.oid, 'TRUNCATE') \
                 AND NOT has_table_privilege($3, relation.oid, 'REFERENCES') \
                 AND NOT has_table_privilege($3, relation.oid, 'TRIGGER') \
                 AND NOT has_table_privilege($6, relation.oid, 'SELECT') \
                 AND NOT has_table_privilege($6, relation.oid, 'INSERT') \
                 AND NOT has_table_privilege($6, relation.oid, 'UPDATE') \
                 AND NOT has_table_privilege($6, relation.oid, 'DELETE'), \
               (SELECT COUNT(*) = 4 \
                  FROM aclexplode(COALESCE( \
                    relation.relacl, acldefault('r', relation.relowner))) privilege \
                  WHERE privilege.grantee <> relation.relowner) \
                 AND NOT EXISTS (SELECT 1 \
                   FROM aclexplode(COALESCE( \
                     relation.relacl, acldefault('r', relation.relowner))) privilege \
                   WHERE privilege.grantee <> relation.relowner \
                     AND (privilege.grantee NOT IN (($2::name)::regrole::oid, \
                                                    ($5::name)::regrole::oid) \
                          OR privilege.is_grantable)) \
             FROM pg_catalog.pg_class relation \
             JOIN pg_catalog.pg_namespace namespace ON namespace.oid = relation.relnamespace \
             JOIN pg_catalog.pg_roles relation_owner ON relation_owner.oid = relation.relowner \
             WHERE namespace.nspname = 'public' AND relation.relname = $1 \
               AND relation.relkind IN ('r', 'p')",
        )
        .bind(ledger_table)
        .bind(&names.request)
        .bind(delivery_worker_role)
        .bind(&names.sec_schema)
        .bind(&names.maintenance)
        .bind(&names.worker)
        .fetch_optional(pool)
        .await
        .with_context(|| {
            format!("inspect session-supervision ledger posture for {ledger_table}")
        })?;
        let Some((
            rls,
            forced,
            owner_safe,
            tenant_policy,
            maintenance_policy,
            exact_policy_set,
            grants,
            exact_acl,
        )) = ledger
        else {
            anyhow::bail!(
                "real-hosted session-supervision ledger `{ledger_table}` is absent; refusing production startup"
            );
        };
        if !(rls
            && forced
            && owner_safe
            && tenant_policy
            && maintenance_policy
            && exact_policy_set
            && grants
            && exact_acl)
        {
            anyhow::bail!(
                "real-hosted session-supervision ledger `{ledger_table}` lacks exact forced-RLS \
                 policies/grants (rls={rls}, forced={forced}, owner_safe={owner_safe}, \
                 tenant_policy={tenant_policy}, maintenance_policy={maintenance_policy}, \
                 exact_policy_set={exact_policy_set}, grants={grants}, exact_acl={exact_acl}); \
                 refusing production startup"
            );
        }
    }

    // Nothing else asserts these relations at boot either: a drift back to
    // unforced RLS or widened authority must refuse startup rather than serve
    // cross-tenant drafts, session events, timeline snapshots, cloud image
    // intents, image-GC runs, login requests, executor policy or policy
    // decisions.
    for (tenant_table, request_privileges, request_sequence_privileges) in
        REAL_HOSTED_SIGNED_REQUEST_TENANT_TABLES
    {
        // The executor gateway's compute-order definers read and update the
        // approval requests as the schema owner.
        let access = if tenant_table == "login_requests" {
            RelationAccess {
                owner: Some(LOGIN_REQUESTS_OWNER_ACCESS),
                worker: None,
                member_owner: false,
            }
        } else if tenant_table == "chat_org_installs" {
            // The webhook install resolvers read the installs as the schema
            // owner.
            RelationAccess {
                owner: Some(CHAT_ORG_INSTALLS_OWNER_ACCESS),
                worker: None,
                member_owner: false,
            }
        } else if ah_local_db::is_hosted_history_owner_relation(tenant_table) {
            RelationAccess {
                member_owner: true,
                ..RelationAccess::default()
            }
        } else {
            RelationAccess::default()
        };
        validate_real_hosted_signed_request_tenant_relation(
            pool,
            names,
            delivery_worker_role,
            TenantRelation::keyed_by_org_id(tenant_table),
            request_privileges,
            request_sequence_privileges,
            access,
        )
        .await?;
    }

    // Tenant relations no hosted path reads or writes: a drift back to
    // unforced RLS, or any serving authority at all, refuses startup rather
    // than expose cross-tenant agents, runtimes or durable-HA control-plane
    // rows to the request login.
    for unserved_table in REAL_HOSTED_UNSERVED_TENANT_TABLES {
        validate_real_hosted_signed_request_tenant_relation(
            pool,
            names,
            delivery_worker_role,
            TenantRelation::keyed_by_org_id(unserved_table),
            "",
            "",
            RelationAccess::default(),
        )
        .await?;
    }

    // Tenant-less relations no hosted path reads or writes: any grant back to
    // a serving role (or PUBLIC) would expose every organization's rows.
    for unserved_table in REAL_HOSTED_UNSERVED_TENANTLESS_TABLES {
        validate_real_hosted_unserved_tenantless_relation(pool, unserved_table).await?;
    }

    // The hub HA relations (SEC-890): no hosted serving path reads or writes
    // them, so any request-login privilege on one refuses startup.
    validate_real_hosted_hub_ha_relations(pool, &names.request).await?;

    // `share_grants` holds live permalink capability tokens. The same forced
    // floor, plus the SELECT-only policy and SELECT grant through which the
    // resolver's NOLOGIN owner reads it, and the resolver's own hardening.
    validate_real_hosted_signed_request_tenant_relation(
        pool,
        names,
        delivery_worker_role,
        TenantRelation::keyed_by_org_id("share_grants"),
        REAL_HOSTED_SHARE_GRANTS_REQUEST_PRIVILEGES,
        "",
        RelationAccess {
            owner: Some(SHARE_GRANTS_OWNER_ACCESS),
            worker: None,
            member_owner: false,
        },
    )
    .await?;
    validate_real_hosted_share_grant_resolver(pool, names, delivery_worker_role).await?;
    validate_real_hosted_chat_install_resolvers(pool, names, delivery_worker_role).await?;

    // `resource_intents` (the Task-Resource-Management ledger) is keyed by
    // its nullable `owner_org_id`: a drift that widens the tenant policy to
    // NULL-owner rows, adds a worker (reaper) policy or grant, or widens the
    // request role's authority refuses startup rather than expose one org's
    // resource obligations, or the deployment's, to another. The schema
    // owner's SELECT-only policy (every intent on the signed org's own
    // branches, for the ledger-clearing function) must be exactly that.
    let quoted_ledger_security_schema =
        ah_platform_api::hosted_boot::quote_ident(&names.sec_schema)
            .map_err(|error| anyhow::anyhow!("quote the platform security schema: {error}"))?;
    let ledger_policy_using =
        ah_local_db::hosted_org_resource_ledger_clear_policy_using(&quoted_ledger_security_schema);
    validate_real_hosted_signed_request_tenant_relation(
        pool,
        names,
        delivery_worker_role,
        TenantRelation {
            table: "resource_intents",
            tenant_column: "owner_org_id",
            request_column_privileges: "",
        },
        REAL_HOSTED_RESOURCE_INTENTS_REQUEST_PRIVILEGES,
        "",
        RelationAccess {
            owner: Some(OwnerAccess {
                policy: Some(ah_local_db::HOSTED_ORG_RESOURCE_LEDGER_CLEAR_POLICY),
                policy_using: &ledger_policy_using,
                table_privileges: "SELECT",
                column_privileges: "",
                update_policy: None,
            }),
            worker: None,
            member_owner: false,
        },
    )
    .await?;

    // `resource_branches` (the ledger's ownership roots) is keyed by its
    // nullable `owner_org_id` too. A request DELETE there would cascade into
    // another org's intents as the table owner, so a drift back to unforced
    // RLS, a widened policy, any worker authority, any request DELETE, or any
    // UPDATE beyond `last_seen` (a rename or re-owning) refuses startup. Only
    // the ledger-clearing function's owner deletes a branch, and it holds
    // exactly SELECT, DELETE and UPDATE of `last_seen`.
    validate_real_hosted_signed_request_tenant_relation(
        pool,
        names,
        delivery_worker_role,
        TenantRelation {
            table: "resource_branches",
            tenant_column: "owner_org_id",
            request_column_privileges: REAL_HOSTED_RESOURCE_BRANCHES_REQUEST_COLUMN_PRIVILEGES,
        },
        REAL_HOSTED_RESOURCE_BRANCHES_REQUEST_PRIVILEGES,
        "",
        RelationAccess {
            owner: Some(RESOURCE_BRANCHES_OWNER_ACCESS),
            worker: None,
            member_owner: false,
        },
    )
    .await?;
    validate_real_hosted_org_resource_ledger_clear(
        pool,
        names,
        delivery_worker_role,
        &quoted_ledger_security_schema,
    )
    .await?;

    // `workspaces` is read and moved between teams by the platform
    // team-management handlers, and created, registered, enrolled,
    // unenrolled and deleted by the product catalog API, all in the signed org
    // transaction. The workspace feed's commit sweep reads the enrolled
    // workspaces that accepted a revision on the background login, SELECT only,
    // through its own policy. A drift back to unforced RLS, a widened policy
    // (the sweep's included), any other worker authority, a lost request
    // DELETE, any UPDATE beyond `team_id` and the enrollment columns (a rename,
    // an identity change or a re-homing), or any sequence authority beyond USAGE
    // refuses startup rather than expose or let a request rewrite another
    // organization's workspaces.
    validate_real_hosted_signed_request_tenant_relation(
        pool,
        names,
        delivery_worker_role,
        TenantRelation {
            table: "workspaces",
            tenant_column: "org_id",
            request_column_privileges: REAL_HOSTED_WORKSPACES_REQUEST_COLUMN_PRIVILEGES,
        },
        REAL_HOSTED_WORKSPACES_REQUEST_PRIVILEGES,
        REAL_HOSTED_WORKSPACES_REQUEST_SEQUENCE_PRIVILEGES,
        RelationAccess {
            owner: None,
            worker: Some(WORKSPACES_SWEEP_ACCESS),
            member_owner: false,
        },
    )
    .await?;

    // The vault-sync relations, split by owner kind (Platform-Login-and-
    // Credential-Sync "Hosted vault storage"): the personal relations under
    // the forced user floor, the organization relations under the forced
    // tenant floor with the request role's owner policies. A drift back to
    // unforced RLS, a widened or missing policy, a request DELETE or wider
    // UPDATE, or any worker authority refuses startup rather than let one
    // user or organization read, forge or erase another's devices, objects
    // or directory entries.
    for relation in ah_local_db::HOSTED_VAULT_RELATIONS {
        validate_real_hosted_vault_relation(pool, names, delivery_worker_role, relation).await?;
    }

    // The public telemetry badge relations (Hosted-Tenant-Isolation.md class
    // B): user-scoped data that spans organizations, reachable only by the
    // badge service role, which the request login assumes explicitly and
    // never inherits. A request privilege, an inherited badge membership, a
    // widened policy or any worker authority refuses startup rather than let
    // an ordinary request read one user's badge ledger or settings, or
    // another organization's.
    let badge_role = ah_local_db::hosted_badge_service_role(&names.request)
        .context("derive hosted badge service role")?;
    validate_real_hosted_badge_service_role(pool, names, &badge_role).await?;
    for relation in ah_local_db::HOSTED_BADGE_RELATIONS {
        validate_real_hosted_badge_relation(
            pool,
            names,
            delivery_worker_role,
            &badge_role,
            relation,
        )
        .await?;
    }

    // `executor_features` (the executor capability inventory) is keyed by
    // the org of each executor's issued SVID. Hosted placement reads it in
    // the signed org transaction and the executor gateway writes it through
    // one cross-org policy scoped to its dedicated login. A drift back to
    // unforced RLS, a widened policy, any request write, any worker authority
    // or a widened gateway grant refuses startup rather than let one org see,
    // forge or erase another org's executors.
    let gateway_role = ah_local_db::hosted_executor_gateway_role(&names.worker)
        .context("derive hosted executor gateway role")?;
    // The gateway login itself first: a widened login (a parent role, a
    // member, a privileged attribute) would otherwise surface only as a
    // confusing drift on whichever relation happens to be checked next.
    validate_real_hosted_executor_gateway_role(pool, &gateway_role).await?;
    validate_real_hosted_executor_features_relation(
        pool,
        names,
        delivery_worker_role,
        &gateway_role,
    )
    .await?;

    // The executor gateway's control plane: its login, `server_nodes`,
    // `executor_gateways`, `issued_svids`, its slice of `commands` and the
    // presence resolver.
    validate_real_hosted_executor_gateway_control_plane(
        pool,
        names,
        delivery_worker_role,
        &gateway_role,
    )
    .await
}

/// Exact effective request privileges on `executor_features`, sorted and
/// comma-separated: placement only reads the inventory
/// (`EXECUTOR_FEATURES_REQUEST_PRIVILEGES` in `crates/ah-migrate/src/lib.rs`).
const REAL_HOSTED_EXECUTOR_FEATURES_REQUEST_PRIVILEGES: &str = "SELECT";

/// Exact effective privileges of the executor-gateway login on
/// `executor_features`, sorted and comma-separated: replace-on-`Hello` and
/// clear-on-disconnect are DELETE and INSERT, and DELETE's WHERE needs SELECT
/// (`EXECUTOR_FEATURES_GATEWAY_PRIVILEGES` in `crates/ah-migrate/src/lib.rs`).
/// Its UPDATE is column-level
/// ([`ah_local_db::HOSTED_EXECUTOR_FEATURES_GATEWAY_UPDATE_COLUMNS`]), so
/// `has_table_privilege(..., 'UPDATE')` is false.
const REAL_HOSTED_EXECUTOR_FEATURES_GATEWAY_PRIVILEGES: &str = "DELETE,INSERT,SELECT";

/// Assert `executor_features` carries exactly the posture ah-migrate
/// converges: ENABLE+FORCE RLS; a safe owner; exactly three policies — the
/// signed-org `ah_tenant_isolation` keyed by `org_id`, the gated SELECT-only
/// `ah_maintenance_read`, and the gateway's
/// [`ah_local_db::HOSTED_EXECUTOR_FEATURES_GATEWAY_POLICY`] (`ALL`, permissive,
/// `USING (true) WITH CHECK (true)`, scoped to the executor-gateway login
/// only); effective privileges of exactly
/// [`REAL_HOSTED_EXECUTOR_FEATURES_REQUEST_PRIVILEGES`] for the request role,
/// `SELECT` for maintenance, [`REAL_HOSTED_EXECUTOR_FEATURES_GATEWAY_PRIVILEGES`]
/// for the gateway and nothing for the platform or delivery worker; a direct
/// ACL of exactly those non-grantable entries; and a column ACL of exactly the
/// gateway's non-grantable UPDATE of
/// [`ah_local_db::HOSTED_EXECUTOR_FEATURES_GATEWAY_UPDATE_COLUMNS`] (a
/// heartbeat's health diff), with no other column privilege for any role.
async fn validate_real_hosted_executor_features_relation(
    pool: &sqlx::AnyPool,
    names: &ah_platform_api::schema::PgNames,
    delivery_worker_role: &str,
    gateway_role: &str,
) -> Result<()> {
    type ExecutorFeaturesPosture = (
        bool,
        bool,
        bool,
        bool,
        bool,
        bool,
        i64,
        String,
        String,
        String,
        String,
        String,
        String,
        String,
    );
    let effective = |role: &str| {
        format!(
            "COALESCE((SELECT string_agg(privilege, ',' ORDER BY privilege) \
               FROM unnest(ARRAY['SELECT', 'INSERT', 'UPDATE', 'DELETE', 'TRUNCATE', \
                                 'REFERENCES', 'TRIGGER']) privilege \
               WHERE has_table_privilege({role}, relation.oid, privilege)), '')"
        )
    };
    let sql = format!(
        "SELECT relation.relrowsecurity, relation.relforcerowsecurity, \
           relation_owner.rolname NOT IN ($2, $3, $5, $6, $8), \
           EXISTS (SELECT 1 FROM pg_catalog.pg_policy policy \
             WHERE policy.polrelid = relation.oid \
               AND policy.polname = 'ah_tenant_isolation' \
               AND policy.polcmd = '*' AND policy.polpermissive \
               AND policy.polroles = '{{0}}'::oid[] \
               AND translate(pg_get_expr(policy.polqual, policy.polrelid), ' ()', '') \
                   IN (format('org_id::text=%s.current_org_id', $4), \
                       format('org_id=%s.current_org_id', $4)) \
               AND translate(pg_get_expr(policy.polwithcheck, policy.polrelid), ' ()', '') \
                   IN (format('org_id::text=%s.current_org_id', $4), \
                       format('org_id=%s.current_org_id', $4))), \
           EXISTS (SELECT 1 FROM pg_catalog.pg_policy policy \
             WHERE policy.polrelid = relation.oid \
               AND policy.polname = 'ah_maintenance_read' \
               AND policy.polcmd = 'r' AND policy.polpermissive \
               AND policy.polroles = ARRAY[($5::name)::regrole::oid] \
               AND translate(pg_get_expr(policy.polqual, policy.polrelid), ' ()', '') \
                   = 'current_setting''ah.maintenance''::text,true=''on''::text' \
               AND policy.polwithcheck IS NULL), \
           EXISTS (SELECT 1 FROM pg_catalog.pg_policy policy \
             WHERE policy.polrelid = relation.oid \
               AND policy.polname = $7 \
               AND policy.polcmd = '*' AND policy.polpermissive \
               AND policy.polroles = ARRAY[($3::name)::regrole::oid] \
               AND pg_get_expr(policy.polqual, policy.polrelid) = 'true' \
               AND pg_get_expr(policy.polwithcheck, policy.polrelid) = 'true'), \
           (SELECT COUNT(*) FROM pg_catalog.pg_policy policy \
             WHERE policy.polrelid = relation.oid), \
           {request_effective}, {maintenance_effective}, {gateway_effective}, \
           {worker_effective}, {delivery_effective}, \
           COALESCE((SELECT string_agg(pg_get_userbyid(privilege.grantee)::text || ':' \
                          || privilege.privilege_type \
                          || CASE WHEN privilege.is_grantable THEN '*' ELSE '' END, \
                        ',' ORDER BY (pg_get_userbyid(privilege.grantee)::text || ':' \
                                      || privilege.privilege_type) COLLATE \"C\") \
             FROM aclexplode(COALESCE( \
               relation.relacl, acldefault('r', relation.relowner))) privilege \
             WHERE privilege.grantee <> relation.relowner), ''), \
           COALESCE((SELECT string_agg(attribute.attname::text || ':' \
                          || CASE WHEN privilege.grantee = 0 THEN 'PUBLIC' \
                                  ELSE pg_get_userbyid(privilege.grantee)::text END \
                          || ':' || privilege.privilege_type \
                          || CASE WHEN privilege.is_grantable THEN '*' ELSE '' END, \
                        ',' ORDER BY (attribute.attname::text || ':' \
                                      || CASE WHEN privilege.grantee = 0 THEN 'PUBLIC' \
                                              ELSE pg_get_userbyid(privilege.grantee)::text \
                                         END || ':' || privilege.privilege_type) \
                                     COLLATE \"C\") \
             FROM pg_catalog.pg_attribute attribute \
             CROSS JOIN LATERAL aclexplode(attribute.attacl) privilege \
             WHERE attribute.attrelid = relation.oid \
               AND privilege.grantee <> relation.relowner), '') \
         FROM pg_catalog.pg_class relation \
         JOIN pg_catalog.pg_namespace namespace ON namespace.oid = relation.relnamespace \
         JOIN pg_catalog.pg_roles relation_owner ON relation_owner.oid = relation.relowner \
         WHERE namespace.nspname = 'public' AND relation.relname = $1 \
           AND relation.relkind IN ('r', 'p')",
        request_effective = effective("$2"),
        maintenance_effective = effective("$5"),
        gateway_effective = effective("$3"),
        worker_effective = effective("$6"),
        delivery_effective = effective("$8"),
    );
    let posture: Option<ExecutorFeaturesPosture> = sqlx::query_as(&sql)
        .bind("executor_features")
        .bind(&names.request)
        .bind(gateway_role)
        .bind(&names.sec_schema)
        .bind(&names.maintenance)
        .bind(&names.worker)
        .bind(ah_local_db::HOSTED_EXECUTOR_FEATURES_GATEWAY_POLICY)
        .bind(delivery_worker_role)
        .fetch_optional(pool)
        .await
        .context("inspect executor inventory relation posture for executor_features")?;
    let Some((
        rls,
        forced,
        owner_safe,
        tenant_policy,
        maintenance_policy,
        gateway_policy,
        policy_count,
        request_privileges,
        maintenance_privileges,
        gateway_privileges,
        worker_privileges,
        delivery_privileges,
        direct_acl,
        column_acl,
    )) = posture
    else {
        anyhow::bail!(
            "real-hosted executor inventory relation `executor_features` is absent; \
             refusing production startup"
        );
    };
    let mut expected_acl: Vec<String> = vec![
        format!("{}:SELECT", names.request),
        format!("{}:SELECT", names.maintenance),
    ];
    expected_acl.extend(
        REAL_HOSTED_EXECUTOR_FEATURES_GATEWAY_PRIVILEGES
            .split(',')
            .map(|privilege| format!("{gateway_role}:{privilege}")),
    );
    expected_acl.sort();
    let exact_policy_set = policy_count == 3;
    let grants = request_privileges == REAL_HOSTED_EXECUTOR_FEATURES_REQUEST_PRIVILEGES
        && maintenance_privileges == "SELECT"
        && gateway_privileges == REAL_HOSTED_EXECUTOR_FEATURES_GATEWAY_PRIVILEGES
        && worker_privileges.is_empty()
        && delivery_privileges.is_empty();
    let exact_acl = direct_acl == expected_acl.join(",");
    let mut expected_column_acl: Vec<String> =
        ah_local_db::HOSTED_EXECUTOR_FEATURES_GATEWAY_UPDATE_COLUMNS
            .iter()
            .map(|column| format!("{column}:{gateway_role}:UPDATE"))
            .collect();
    expected_column_acl.sort();
    let exact_column_acl = column_acl == expected_column_acl.join(",");
    if !(rls
        && forced
        && owner_safe
        && tenant_policy
        && maintenance_policy
        && gateway_policy
        && exact_policy_set
        && grants
        && exact_acl
        && exact_column_acl)
    {
        anyhow::bail!(
            "real-hosted executor inventory relation `executor_features` lacks exact \
             forced-RLS policies/grants (rls={rls}, forced={forced}, owner_safe={owner_safe}, \
             tenant_policy={tenant_policy}, maintenance_policy={maintenance_policy}, \
             gateway_policy={gateway_policy}, exact_policy_set={exact_policy_set}, \
             grants={grants}, exact_acl={exact_acl}, exact_column_acl={exact_column_acl}); \
             refusing production startup"
        );
    }
    Ok(())
}

/// The pinned shape of one product SECURITY DEFINER function whose only
/// caller is the request role.
struct RequestDefinerSpec<'a> {
    function: &'a str,
    /// The argument list as `pg_get_function_arguments` prints it.
    arguments: &'a str,
    /// The result as `pg_get_function_result` prints it.
    result: &'a str,
    search_path: &'a str,
    body: &'a str,
    /// `pg_language.lanname` of the body: `sql` for the read-only resolvers,
    /// `plpgsql` for the resource-ledger clearing function.
    language: &'a str,
    /// `pg_proc.provolatile`: `s` (STABLE) for the read-only resolvers, `v`
    /// (VOLATILE) for the resource-ledger clearing function.
    volatility: &'a str,
}

/// Assert a product SECURITY DEFINER function carries exactly the hardening
/// ah-migrate converges (`converge_request_definer`): the only routine of that
/// name in `public`; SECURITY DEFINER; owned by the platform schema owner; the
/// exact pinned `search_path`; a plain non-leakproof function of the spec's
/// language and volatility with the exact arguments and result; the exact
/// body; a direct ACL whose only
/// non-owner entry is `grantee`'s non-grantable EXECUTE (so no PUBLIC); and
/// effective EXECUTE for `grantee` but neither the platform worker,
/// maintenance, nor any of `denied_roles`. `grantee` is the request role for
/// every resolver but the gateway's session-placement predicate, which only the
/// executor-gateway login executes.
async fn validate_real_hosted_request_definer(
    pool: &sqlx::AnyPool,
    names: &ah_platform_api::schema::PgNames,
    label: &str,
    spec: &RequestDefinerSpec<'_>,
    grantee: &str,
    denied_roles: &[&str],
) -> Result<()> {
    let function = spec.function;
    let posture: RequestDefinerPosture = sqlx::query_as(
        "WITH routine AS ( \
           SELECT candidate.*, language.lanname AS language_name \
           FROM pg_catalog.pg_proc candidate \
           JOIN pg_catalog.pg_namespace namespace ON namespace.oid = candidate.pronamespace \
           JOIN pg_catalog.pg_language language ON language.oid = candidate.prolang \
           WHERE namespace.nspname = 'public' AND candidate.proname = $1) \
         SELECT (SELECT COUNT(*) FROM routine) = 1, \
           COALESCE((SELECT bool_and(routine.prosecdef) FROM routine), false), \
           COALESCE((SELECT bool_and(pg_get_userbyid(routine.proowner)::text = $2) \
             FROM routine), false), \
           COALESCE((SELECT bool_and(routine.proconfig IS NOT NULL \
               AND routine.proconfig = ARRAY[format('search_path=%s', $3::text)]) \
             FROM routine), false), \
           COALESCE((SELECT bool_and(routine.prokind = 'f' AND routine.language_name = $8 \
               AND routine.provolatile::text = $9 AND NOT routine.proleakproof \
               AND pg_get_function_arguments(routine.oid) = $4 \
               AND pg_get_function_result(routine.oid) = $5) \
             FROM routine), false), \
           COALESCE((SELECT bool_and(regexp_replace(btrim(routine.prosrc), '\\s+', ' ', 'g') \
               = regexp_replace(btrim($6::text), '\\s+', ' ', 'g')) \
             FROM routine), false), \
           COALESCE((SELECT bool_and( \
               (SELECT COUNT(*) FROM aclexplode(COALESCE( \
                  routine.proacl, acldefault('f', routine.proowner))) privilege \
                WHERE privilege.grantee <> routine.proowner) = 1 \
               AND EXISTS (SELECT 1 FROM aclexplode(COALESCE( \
                  routine.proacl, acldefault('f', routine.proowner))) privilege \
                WHERE privilege.grantee = ($7::name)::regrole::oid \
                  AND privilege.privilege_type = 'EXECUTE' \
                  AND NOT privilege.is_grantable)) \
             FROM routine), false), \
           COALESCE((SELECT bool_and(has_function_privilege($7, routine.oid, 'EXECUTE')) \
             FROM routine), false)",
    )
    .bind(function)
    .bind(&names.owner)
    .bind(spec.search_path)
    .bind(spec.arguments)
    .bind(spec.result)
    .bind(spec.body)
    .bind(grantee)
    .bind(spec.language)
    .bind(spec.volatility)
    .fetch_one(pool)
    .await
    .with_context(|| format!("inspect SECURITY DEFINER posture for {function}"))?;
    let (single, security_definer, owner, search_path, shape, body, acl, request_execute) = posture;
    let mut denied_execute = false;
    for role in [names.worker.as_str(), names.maintenance.as_str()]
        .into_iter()
        .chain(denied_roles.iter().copied())
    {
        let executes: bool = sqlx::query_scalar(
            "SELECT COALESCE(bool_or(has_function_privilege($1, routine.oid, 'EXECUTE')), false) \
             FROM pg_catalog.pg_proc routine \
             JOIN pg_catalog.pg_namespace namespace ON namespace.oid = routine.pronamespace \
             WHERE namespace.nspname = 'public' AND routine.proname = $2",
        )
        .bind(role)
        .bind(function)
        .fetch_one(pool)
        .await
        .with_context(|| format!("inspect EXECUTE of {role} on {function}"))?;
        denied_execute |= executes;
    }
    let execute = request_execute && !denied_execute;
    if !(single && security_definer && owner && search_path && shape && body && acl && execute) {
        anyhow::bail!(
            "real-hosted {label} `{function}` lacks its exact SECURITY DEFINER hardening \
             (single={single}, security_definer={security_definer}, owner={owner}, \
             search_path={search_path}, shape={shape}, body={body}, acl={acl}, \
             execute={execute}); refusing production startup"
        );
    }
    Ok(())
}

/// The dedicated executor-gateway login
/// ([`ah_local_db::hosted_executor_gateway_role`]) is a product-owned LOGIN
/// role with no parent role at all: it must not inherit the platform worker's
/// cross-organization authority, nor any other role's. It must be NOINHERIT
/// and carry no privileged attribute. PostgreSQL 16 may retain one inert
/// creator edge (`ADMIN`, but neither `INHERIT` nor `SET`), granted by a
/// bootstrap superuser; no other role may assume or inherit the gateway
/// identity.
async fn validate_real_hosted_executor_gateway_role(
    pool: &sqlx::AnyPool,
    gateway_role: &str,
) -> Result<()> {
    let safe: bool = sqlx::query_scalar(
        "SELECT role.rolcanlogin AND NOT role.rolsuper AND NOT role.rolbypassrls \
                AND NOT role.rolcreatedb AND NOT role.rolcreaterole \
                AND NOT role.rolinherit AND NOT role.rolreplication \
                AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_auth_members membership \
                                WHERE membership.member = role.oid) \
                AND ( \
                  NOT EXISTS (SELECT 1 FROM pg_catalog.pg_auth_members membership \
                              WHERE membership.roleid = role.oid) \
                  OR ( \
                    (SELECT COUNT(*) FROM pg_catalog.pg_auth_members membership \
                     WHERE membership.roleid = role.oid) = 1 \
                    AND EXISTS ( \
                      SELECT 1 FROM pg_catalog.pg_auth_members membership \
                      JOIN pg_catalog.pg_roles grantor ON grantor.oid = membership.grantor \
                      WHERE membership.roleid = role.oid \
                        AND membership.admin_option \
                        AND NOT membership.inherit_option \
                        AND NOT membership.set_option \
                        AND grantor.rolsuper))) \
         FROM pg_catalog.pg_roles role WHERE role.rolname = $1",
    )
    .bind(gateway_role)
    .fetch_optional(pool)
    .await
    .context("inspect executor-gateway role posture")?
    .unwrap_or(false);
    if !safe {
        anyhow::bail!(
            "real-hosted executor-gateway role `{gateway_role}` is absent or has unsafe \
             attributes or memberships; refusing production startup"
        );
    }
    Ok(())
}

/// The roles whose effective privileges the exact relation checks pin.
struct HostedPrincipals<'a> {
    request: &'a str,
    maintenance: &'a str,
    worker: &'a str,
    delivery: &'a str,
    gateway: &'a str,
}

/// The exact catalog posture of one product relation, as rendered by
/// [`hosted_relation_posture`].
#[derive(Debug, PartialEq, Eq)]
struct RelationPosture {
    /// `rls=<enabled> forced=<forced> owner_safe=<bool>`.
    flags: String,
    /// Every policy, sorted by name: `name|cmd|roles|using|check`, roles as
    /// `PUBLIC` or `+`-joined names, expressions with blanks and parentheses
    /// removed and `::text=` normalized to `=`.
    policies: Vec<String>,
    /// The direct relation ACL without the owner: `role:PRIVILEGE`, `*` marking
    /// a grantable entry, sorted.
    acl: Vec<String>,
    /// The column ACLs: `column:role:PRIVILEGE`, sorted.
    column_acl: Vec<String>,
    /// Effective table privileges of request, maintenance, platform worker,
    /// delivery worker and gateway, in that order: `role=PRIV,PRIV`.
    effective: Vec<String>,
}

/// Read the [`RelationPosture`] of `public.<table>`, or `None` when absent.
async fn hosted_relation_posture(
    pool: &sqlx::AnyPool,
    principals: &HostedPrincipals<'_>,
    table: &str,
) -> Result<Option<RelationPosture>> {
    let relation = format!("public.{table}");
    let flags: Option<String> = sqlx::query_scalar(
        "SELECT 'rls=' || relation.relrowsecurity::text \
                || ' forced=' || relation.relforcerowsecurity::text \
                || ' owner_safe=' || (pg_get_userbyid(relation.relowner)::text \
                     NOT IN ($2, $3, $4, $5, $6))::text \
         FROM pg_catalog.pg_class relation \
         JOIN pg_catalog.pg_namespace namespace ON namespace.oid = relation.relnamespace \
         WHERE namespace.nspname = 'public' AND relation.relname = $1 \
           AND relation.relkind IN ('r', 'p')",
    )
    .bind(table)
    .bind(principals.request)
    .bind(principals.maintenance)
    .bind(principals.worker)
    .bind(principals.delivery)
    .bind(principals.gateway)
    .fetch_optional(pool)
    .await
    .with_context(|| format!("inspect relation posture for {table}"))?;
    let Some(flags) = flags else {
        return Ok(None);
    };
    let normalize = |column: &str| {
        format!(
            "COALESCE(replace(translate(pg_get_expr(policy.{column}, policy.polrelid), \
             ' ()', ''), '::text=', '='), '<null>')"
        )
    };
    let policies: Vec<String> = sqlx::query_scalar(&format!(
        "SELECT policy.polname::text || '|' || policy.polcmd::text || '|' \
                || CASE WHEN policy.polpermissive THEN '' ELSE 'restrictive:' END \
                || CASE WHEN policy.polroles = '{{0}}'::oid[] THEN 'PUBLIC' \
                        ELSE (SELECT string_agg(role.rolname::text, '+' ORDER BY role.rolname) \
                              FROM pg_catalog.pg_roles role \
                              WHERE role.oid = ANY(policy.polroles)) END \
                || '|' || {using} || '|' || {check} \
         FROM pg_catalog.pg_policy policy \
         WHERE policy.polrelid = $1::regclass \
         ORDER BY policy.polname",
        using = normalize("polqual"),
        check = normalize("polwithcheck"),
    ))
    .bind(&relation)
    .fetch_all(pool)
    .await
    .with_context(|| format!("inspect policies of {table}"))?;
    let mut acl: Vec<String> = sqlx::query_scalar(
        "SELECT CASE WHEN privilege.grantee = 0 THEN 'PUBLIC' \
                     ELSE pg_get_userbyid(privilege.grantee)::text END \
                || ':' || privilege.privilege_type \
                || CASE WHEN privilege.is_grantable THEN '*' ELSE '' END AS entry \
         FROM pg_catalog.pg_class relation \
         CROSS JOIN LATERAL aclexplode(COALESCE( \
           relation.relacl, acldefault('r', relation.relowner))) privilege \
         WHERE relation.oid = $1::regclass AND privilege.grantee <> relation.relowner",
    )
    .bind(&relation)
    .fetch_all(pool)
    .await
    .with_context(|| format!("inspect ACL of {table}"))?;
    acl.sort();
    let mut column_acl: Vec<String> = sqlx::query_scalar(
        "SELECT attribute.attname::text || ':' \
                || CASE WHEN privilege.grantee = 0 THEN 'PUBLIC' \
                        ELSE pg_get_userbyid(privilege.grantee)::text END \
                || ':' || privilege.privilege_type \
                || CASE WHEN privilege.is_grantable THEN '*' ELSE '' END AS entry \
         FROM pg_catalog.pg_attribute attribute \
         JOIN pg_catalog.pg_class relation ON relation.oid = attribute.attrelid \
         CROSS JOIN LATERAL aclexplode(attribute.attacl) privilege \
         WHERE attribute.attrelid = $1::regclass \
           AND privilege.grantee <> relation.relowner",
    )
    .bind(&relation)
    .fetch_all(pool)
    .await
    .with_context(|| format!("inspect column ACLs of {table}"))?;
    column_acl.sort();
    let mut effective = Vec::new();
    for role in [
        principals.request,
        principals.maintenance,
        principals.worker,
        principals.delivery,
        principals.gateway,
    ] {
        let privileges: String = sqlx::query_scalar(
            "SELECT COALESCE(string_agg(privilege, ',' ORDER BY privilege), '') \
             FROM unnest(ARRAY['SELECT', 'INSERT', 'UPDATE', 'DELETE', 'TRUNCATE', \
                               'REFERENCES', 'TRIGGER']) privilege \
             WHERE has_table_privilege($1, $2::regclass, privilege)",
        )
        .bind(role)
        .bind(&relation)
        .fetch_one(pool)
        .await
        .with_context(|| format!("inspect effective privileges of {role} on {table}"))?;
        effective.push(format!("{role}={privileges}"));
    }
    Ok(Some(RelationPosture {
        flags,
        policies,
        acl,
        column_acl,
        effective,
    }))
}

/// Refuse startup unless `public.<table>` has exactly `expected`.
async fn require_exact_relation_posture(
    pool: &sqlx::AnyPool,
    principals: &HostedPrincipals<'_>,
    table: &str,
    expected: RelationPosture,
) -> Result<()> {
    let Some(actual) = hosted_relation_posture(pool, principals, table).await? else {
        anyhow::bail!(
            "real-hosted executor-gateway control-plane relation `{table}` is absent; \
             refusing production startup"
        );
    };
    if actual != expected {
        anyhow::bail!(
            "real-hosted executor-gateway control-plane relation `{table}` lacks its exact \
             posture (flags={}, policies={}, acl={}, column_acl={}, effective={}); \
             refusing production startup",
            actual.flags == expected.flags,
            actual.policies == expected.policies,
            actual.acl == expected.acl,
            actual.column_acl == expected.column_acl,
            actual.effective == expected.effective,
        );
    }
    Ok(())
}

/// Exact effective privileges of the executor-gateway login on `commands`,
/// sorted: SELECT and DELETE are table-level; its UPDATE is column-level
/// ([`ah_local_db::HOSTED_COMMANDS_GATEWAY_UPDATE_COLUMNS`]), so
/// `has_table_privilege(..., 'UPDATE')` is false.
const REAL_HOSTED_COMMANDS_GATEWAY_PRIVILEGES: &str = "DELETE,SELECT";

/// Assert the hosted executor-gateway control plane carries exactly the
/// posture `ah-migrate` converges (`converge_executor_gateway_control_plane`
/// in `crates/ah-migrate/src/lib.rs`), and refuse startup otherwise:
///
/// * `server_nodes`: no row security, the gateway's SELECT/INSERT/UPDATE and
///   no other grantee;
/// * `executor_gateways`: the forced tenant floor keyed on `org_id` (the
///   lease's organization), the gateway's `ALL USING (true) WITH CHECK (true)`
///   policy and the schema owner's SELECT-only presence policy, the gateway's
///   SELECT/INSERT/UPDATE, maintenance's gated SELECT and the owner's SELECT,
///   and no privilege for the request role or either worker;
/// * `issued_svids`: the forced tenant floor keyed on `tenant`, the gateway's
///   SELECT-only lookup policy, request SELECT/INSERT plus UPDATE of
///   `revoked_at` only, SELECT for maintenance, the gateway and the resolver
///   owner, and nothing for either worker;
/// * `commands`: besides the platform's PUBLIC tenant policy (which the
///   platform audits), exactly the gateway's own constant-true policy applies
///   to it, and it holds exactly SELECT, DELETE and UPDATE of the
///   claim/result columns;
/// * the presence resolver's SECURITY DEFINER hardening, and that of the
///   gateway's session-placement predicate and compute-order listing and
///   match recorder (each executable by the gateway alone).
///
/// A drift here could let one organization read or forge another's executor
/// enrollment or connection routing, or leave the gateway unable to run. The
/// caller checks the gateway login itself first
/// ([`validate_real_hosted_executor_gateway_role`]).
async fn validate_real_hosted_executor_gateway_control_plane(
    pool: &sqlx::AnyPool,
    names: &ah_platform_api::schema::PgNames,
    delivery_worker_role: &str,
    gateway_role: &str,
) -> Result<()> {
    use ah_local_db::{
        HOSTED_COMMANDS_GATEWAY_POLICY, HOSTED_COMMANDS_GATEWAY_UPDATE_COLUMNS,
        HOSTED_EXECUTOR_GATEWAY_POLICY, HOSTED_EXECUTOR_GATEWAY_PRESENCE_POLICY,
        HOSTED_ISSUED_SVIDS_GATEWAY_POLICY,
    };

    let principals = HostedPrincipals {
        request: &names.request,
        maintenance: &names.maintenance,
        worker: &names.worker,
        delivery: delivery_worker_role,
        gateway: gateway_role,
    };
    let effective = |request: &str, maintenance: &str, gateway: &str| {
        vec![
            format!("{}={request}", names.request),
            format!("{}={maintenance}", names.maintenance),
            format!("{}=", names.worker),
            format!("{delivery_worker_role}="),
            format!("{gateway_role}={gateway}"),
        ]
    };
    let sorted = |mut entries: Vec<String>| {
        entries.sort();
        entries
    };
    let gateway_writes = |role: &str| {
        vec![
            format!("{role}:INSERT"),
            format!("{role}:SELECT"),
            format!("{role}:UPDATE"),
        ]
    };

    require_exact_relation_posture(
        pool,
        &principals,
        "server_nodes",
        RelationPosture {
            flags: "rls=false forced=false owner_safe=true".to_string(),
            policies: Vec::new(),
            acl: sorted(gateway_writes(gateway_role)),
            column_acl: Vec::new(),
            effective: effective("", "", "INSERT,SELECT,UPDATE"),
        },
    )
    .await?;

    // The ownership lease is keyed by organization: the forced tenant floor
    // keyed on `org_id`, with no request access.
    let lease_predicate = format!("org_id={}.current_org_id", names.sec_schema);
    let mut gateways_acl = gateway_writes(gateway_role);
    gateways_acl.push(format!("{}:SELECT", names.owner));
    gateways_acl.push(format!("{}:SELECT", names.maintenance));
    require_exact_relation_posture(
        pool,
        &principals,
        "executor_gateways",
        RelationPosture {
            flags: "rls=true forced=true owner_safe=true".to_string(),
            policies: vec![
                format!("{HOSTED_EXECUTOR_GATEWAY_POLICY}|*|{gateway_role}|true|true"),
                format!(
                    "ah_maintenance_read|r|{}|current_setting'ah.maintenance'::text,true='on'::text\
                     |<null>",
                    names.maintenance
                ),
                format!(
                    "{HOSTED_EXECUTOR_GATEWAY_PRESENCE_POLICY}|r|{}|true|<null>",
                    names.owner
                ),
                format!("ah_tenant_isolation|*|PUBLIC|{lease_predicate}|{lease_predicate}"),
            ],
            acl: sorted(gateways_acl),
            column_acl: Vec::new(),
            effective: effective("", "SELECT", "INSERT,SELECT,UPDATE"),
        },
    )
    .await?;

    let tenant_predicate = format!("tenant={}.current_org_id", names.sec_schema);
    require_exact_relation_posture(
        pool,
        &principals,
        "issued_svids",
        RelationPosture {
            flags: "rls=true forced=true owner_safe=true".to_string(),
            policies: vec![
                format!("{HOSTED_ISSUED_SVIDS_GATEWAY_POLICY}|r|{gateway_role}|true|<null>"),
                format!(
                    "ah_maintenance_read|r|{}|current_setting'ah.maintenance'::text,true='on'::text\
                     |<null>",
                    names.maintenance
                ),
                format!("ah_tenant_isolation|*|PUBLIC|{tenant_predicate}|{tenant_predicate}"),
            ],
            acl: sorted(vec![
                format!("{gateway_role}:SELECT"),
                format!("{}:SELECT", names.maintenance),
                format!("{}:SELECT", names.owner),
                format!("{}:INSERT", names.request),
                format!("{}:SELECT", names.request),
            ]),
            column_acl: vec![format!("revoked_at:{}:UPDATE", names.request)],
            effective: effective("INSERT,SELECT", "SELECT", "SELECT"),
        },
    )
    .await?;

    // Executor credential grants (Durable-Execution-State-and-HA.md §4, "No
    // long-lived secrets in durable payloads"): the forced tenant floor; the
    // product background login installs and deletes them with their command;
    // the gateway reads one with its command and burns it (UPDATE of the burn
    // columns only); the request role and the platform worker hold nothing.
    let grant_predicate = format!("org_id={}.current_org_id", names.sec_schema);
    let mut grant_policies = vec![
        format!(
            "{}|*|{gateway_role}|true|true",
            ah_local_db::HOSTED_CREDENTIAL_GRANTS_GATEWAY_POLICY
        ),
        format!(
            "{}|*|{delivery_worker_role}|true|true",
            ah_local_db::HOSTED_CREDENTIAL_GRANTS_DELIVERY_POLICY
        ),
        format!(
            "ah_maintenance_read|r|{}|current_setting'ah.maintenance'::text,true='on'::text|<null>",
            names.maintenance
        ),
        format!("ah_tenant_isolation|*|PUBLIC|{grant_predicate}|{grant_predicate}"),
    ];
    grant_policies.sort();
    require_exact_relation_posture(
        pool,
        &principals,
        "executor_credential_grants",
        RelationPosture {
            flags: "rls=true forced=true owner_safe=true".to_string(),
            policies: grant_policies,
            acl: sorted(vec![
                format!("{gateway_role}:SELECT"),
                format!("{}:SELECT", names.maintenance),
                format!("{delivery_worker_role}:DELETE"),
                format!("{delivery_worker_role}:INSERT"),
                format!("{delivery_worker_role}:SELECT"),
                format!("{delivery_worker_role}:UPDATE"),
            ]),
            column_acl: sorted(
                ah_local_db::HOSTED_CREDENTIAL_GRANTS_GATEWAY_UPDATE_COLUMNS
                    .iter()
                    .map(|column| format!("{column}:{gateway_role}:UPDATE"))
                    .collect(),
            ),
            effective: vec![
                format!("{}=", names.request),
                format!("{}=SELECT", names.maintenance),
                format!("{}=", names.worker),
                format!("{delivery_worker_role}=DELETE,INSERT,SELECT,UPDATE"),
                format!("{gateway_role}=SELECT"),
            ],
        },
    )
    .await?;

    // `commands` belongs to the platform registry: only the gateway's slice
    // is product-owned, so only that slice is pinned here.
    // The platform owns (and audits) the PUBLIC tenant policy's expression;
    // only which policies apply to the gateway, and the exact shape of its
    // own, are pinned here.
    let applicable: Vec<String> = sqlx::query_scalar(
        "SELECT policy.polname::text || '|' \
                || CASE WHEN policy.polroles = '{0}'::oid[] THEN 'PUBLIC' \
                        ELSE (SELECT string_agg(role.rolname::text, '+' ORDER BY role.rolname) \
                              FROM pg_catalog.pg_roles role \
                              WHERE role.oid = ANY(policy.polroles)) END \
                || CASE WHEN policy.polroles = '{0}'::oid[] THEN '' \
                        ELSE '|' || policy.polcmd::text || '|' || policy.polpermissive::text \
                             || '|' || COALESCE(pg_get_expr(policy.polqual, policy.polrelid), \
                                                '<null>') \
                             || '|' || COALESCE(pg_get_expr(policy.polwithcheck, \
                                                            policy.polrelid), '<null>') END \
         FROM pg_catalog.pg_policy policy \
         WHERE policy.polrelid = 'public.commands'::regclass \
           AND (policy.polroles = '{0}'::oid[] \
                OR EXISTS (SELECT 1 FROM unnest(policy.polroles) policy_role \
                           WHERE pg_has_role($1, policy_role, 'MEMBER'))) \
         ORDER BY policy.polname",
    )
    .bind(gateway_role)
    .fetch_all(pool)
    .await
    .context("inspect the executor gateway's policies on commands")?;
    let gateway_entries: Vec<String> = sqlx::query_scalar(
        "SELECT entry FROM ( \
           SELECT privilege.privilege_type \
                  || CASE WHEN privilege.is_grantable THEN '*' ELSE '' END AS entry \
           FROM pg_catalog.pg_class relation \
           CROSS JOIN LATERAL aclexplode(COALESCE( \
             relation.relacl, acldefault('r', relation.relowner))) privilege \
           WHERE relation.oid = 'public.commands'::regclass \
             AND privilege.grantee = ($1::name)::regrole::oid \
           UNION ALL \
           SELECT attribute.attname::text || ':' || privilege.privilege_type \
                  || CASE WHEN privilege.is_grantable THEN '*' ELSE '' END \
           FROM pg_catalog.pg_attribute attribute \
           CROSS JOIN LATERAL aclexplode(attribute.attacl) privilege \
           WHERE attribute.attrelid = 'public.commands'::regclass \
             AND privilege.grantee = ($1::name)::regrole::oid) entries \
         ORDER BY entry COLLATE \"C\"",
    )
    .bind(gateway_role)
    .fetch_all(pool)
    .await
    .context("inspect the executor gateway's grants on commands")?;
    let gateway_effective: String = sqlx::query_scalar(
        "SELECT COALESCE(string_agg(privilege, ',' ORDER BY privilege), '') \
         FROM unnest(ARRAY['SELECT', 'INSERT', 'UPDATE', 'DELETE', 'TRUNCATE', \
                           'REFERENCES', 'TRIGGER']) privilege \
         WHERE has_table_privilege($1, 'public.commands'::regclass, privilege)",
    )
    .bind(gateway_role)
    .fetch_one(pool)
    .await
    .context("inspect the executor gateway's effective privileges on commands")?;
    // The platform's PUBLIC tenant policy (present wherever the platform
    // catalog shares the product schema, as in production) is the only other
    // policy that may apply to the gateway.
    let expected_policies = vec![format!(
        "{HOSTED_COMMANDS_GATEWAY_POLICY}|{gateway_role}|*|true|true|true"
    )];
    let mut expected_entries = vec!["DELETE".to_string(), "SELECT".to_string()];
    expected_entries.extend(
        HOSTED_COMMANDS_GATEWAY_UPDATE_COLUMNS
            .iter()
            .map(|column| format!("{column}:UPDATE")),
    );
    expected_entries.sort();
    let mut applicable_sorted: Vec<String> = applicable
        .into_iter()
        .filter(|policy| policy != "ah_tenant_isolation|PUBLIC")
        .collect();
    applicable_sorted.sort();
    let mut expected_sorted = expected_policies;
    expected_sorted.sort();
    let policies = applicable_sorted == expected_sorted;
    let grants = gateway_entries == expected_entries;
    let effective_ok = gateway_effective == REAL_HOSTED_COMMANDS_GATEWAY_PRIVILEGES;
    if !(policies && grants && effective_ok) {
        anyhow::bail!(
            "real-hosted executor-gateway command slice on `commands` lacks its exact posture \
             (policies={policies}, grants={grants}, effective={effective_ok}); refusing \
             production startup"
        );
    }

    let quoted_security_schema = ah_platform_api::hosted_boot::quote_ident(&names.sec_schema)
        .map_err(|error| anyhow::anyhow!("quote the platform security schema: {error}"))?;
    validate_real_hosted_request_definer(
        pool,
        names,
        "executor-gateway presence resolver",
        &RequestDefinerSpec {
            function: ah_local_db::HOSTED_EXECUTOR_GATEWAY_PRESENCE_FUNCTION,
            arguments: "",
            result: ah_local_db::HOSTED_EXECUTOR_GATEWAY_PRESENCE_RESULT,
            search_path: ah_local_db::HOSTED_EXECUTOR_GATEWAY_PRESENCE_SEARCH_PATH,
            body: &ah_local_db::hosted_executor_gateway_presence_body(&quoted_security_schema),
            language: "sql",
            volatility: "s",
        },
        &names.request,
        &[delivery_worker_role, gateway_role],
    )
    .await?;

    // The gateway's session-placement predicate (recording-upload tokens):
    // the same hardening, executable by the gateway login alone.
    validate_real_hosted_request_definer(
        pool,
        names,
        "executor-gateway session-placement predicate",
        &RequestDefinerSpec {
            function: ah_local_db::HOSTED_GATEWAY_SESSION_PLACEMENT_FUNCTION,
            arguments: ah_local_db::HOSTED_GATEWAY_SESSION_PLACEMENT_ARGUMENTS,
            result: ah_local_db::HOSTED_GATEWAY_SESSION_PLACEMENT_RESULT,
            search_path: ah_local_db::HOSTED_GATEWAY_SESSION_PLACEMENT_SEARCH_PATH,
            body: ah_local_db::HOSTED_GATEWAY_SESSION_PLACEMENT_BODY,
            language: "sql",
            volatility: "s",
        },
        gateway_role,
        &[names.request.as_str(), delivery_worker_role],
    )
    .await?;

    // The gateway's compute-order definers (AQ8): the same hardening,
    // executable by the gateway login alone.
    validate_real_hosted_request_definer(
        pool,
        names,
        "executor-gateway compute-order listing",
        &RequestDefinerSpec {
            function: ah_local_db::HOSTED_COMPUTE_ORDERS_FOR_ENROLLMENT_FUNCTION,
            arguments: ah_local_db::HOSTED_COMPUTE_ORDERS_FOR_ENROLLMENT_ARGUMENTS,
            result: ah_local_db::HOSTED_COMPUTE_ORDERS_FOR_ENROLLMENT_RESULT,
            search_path: ah_local_db::HOSTED_COMPUTE_ORDER_DEFINER_SEARCH_PATH,
            body: ah_local_db::HOSTED_COMPUTE_ORDERS_FOR_ENROLLMENT_BODY,
            language: "sql",
            volatility: "s",
        },
        gateway_role,
        &[names.request.as_str(), delivery_worker_role],
    )
    .await?;
    validate_real_hosted_request_definer(
        pool,
        names,
        "executor-gateway compute-order match recorder",
        &RequestDefinerSpec {
            function: ah_local_db::HOSTED_COMPUTE_ORDER_RECORD_ENROLLMENT_FUNCTION,
            arguments: ah_local_db::HOSTED_COMPUTE_ORDER_RECORD_ENROLLMENT_ARGUMENTS,
            result: ah_local_db::HOSTED_COMPUTE_ORDER_RECORD_ENROLLMENT_RESULT,
            search_path: ah_local_db::HOSTED_COMPUTE_ORDER_DEFINER_SEARCH_PATH,
            body: ah_local_db::HOSTED_COMPUTE_ORDER_RECORD_ENROLLMENT_BODY,
            language: "plpgsql",
            volatility: "v",
        },
        gateway_role,
        &[names.request.as_str(), delivery_worker_role],
    )
    .await
}

/// Assert the hosted permalink resolver
/// [`ah_local_db::HOSTED_SHARE_GRANT_RESOLVER_FUNCTION`] carries exactly the
/// hardening ah-migrate converges (see [`validate_real_hosted_request_definer`]):
/// keyed by `(p_session_id, p_token)`, returning only the scoped descriptor,
/// with the exact body (session AND token AND not revoked AND not expired), and
/// not executable by the delivery worker.
async fn validate_real_hosted_share_grant_resolver(
    pool: &sqlx::AnyPool,
    names: &ah_platform_api::schema::PgNames,
    delivery_worker_role: &str,
) -> Result<()> {
    validate_real_hosted_request_definer(
        pool,
        names,
        "share-grant resolver",
        &RequestDefinerSpec {
            function: ah_local_db::HOSTED_SHARE_GRANT_RESOLVER_FUNCTION,
            arguments: ah_local_db::HOSTED_SHARE_GRANT_RESOLVER_ARGUMENTS,
            result: ah_local_db::HOSTED_SHARE_GRANT_RESOLVER_RESULT,
            search_path: ah_local_db::HOSTED_SHARE_GRANT_RESOLVER_SEARCH_PATH,
            body: ah_local_db::HOSTED_SHARE_GRANT_RESOLVER_BODY,
            language: "sql",
            volatility: "s",
        },
        &names.request,
        &[delivery_worker_role],
    )
    .await
}

/// Assert the hosted webhook install resolvers
/// [`ah_local_db::HOSTED_GITHUB_INSTALL_RESOLVER_FUNCTION`] (keyed by the forge
/// installation id of an App-signed GitHub delivery) and
/// [`ah_local_db::HOSTED_GITLAB_INSTALL_RESOLVER_FUNCTION`] (keyed by the hook
/// URL's install id and routing secret) carry exactly the hardening ah-migrate
/// converges (see [`validate_real_hosted_request_definer`]): the exact
/// arguments, the `(install_id, org_id)` result only, the exact body, and not
/// executable by the delivery worker.
async fn validate_real_hosted_chat_install_resolvers(
    pool: &sqlx::AnyPool,
    names: &ah_platform_api::schema::PgNames,
    delivery_worker_role: &str,
) -> Result<()> {
    for (label, function, arguments, body) in [
        (
            "GitHub webhook install resolver",
            ah_local_db::HOSTED_GITHUB_INSTALL_RESOLVER_FUNCTION,
            ah_local_db::HOSTED_GITHUB_INSTALL_RESOLVER_ARGUMENTS,
            ah_local_db::HOSTED_GITHUB_INSTALL_RESOLVER_BODY,
        ),
        (
            "GitLab webhook install resolver",
            ah_local_db::HOSTED_GITLAB_INSTALL_RESOLVER_FUNCTION,
            ah_local_db::HOSTED_GITLAB_INSTALL_RESOLVER_ARGUMENTS,
            ah_local_db::HOSTED_GITLAB_INSTALL_RESOLVER_BODY,
        ),
    ] {
        validate_real_hosted_request_definer(
            pool,
            names,
            label,
            &RequestDefinerSpec {
                function,
                arguments,
                result: ah_local_db::HOSTED_CHAT_INSTALL_RESOLVER_RESULT,
                search_path: ah_local_db::HOSTED_CHAT_INSTALL_RESOLVER_SEARCH_PATH,
                body,
                language: "sql",
                volatility: "s",
            },
            &names.request,
            &[delivery_worker_role],
        )
        .await?;
    }
    Ok(())
}

/// Assert the hosted resource-ledger clearing function
/// [`ah_local_db::HOSTED_ORG_RESOURCE_LEDGER_CLEAR_FUNCTION`] carries exactly
/// the hardening ah-migrate converges (see
/// [`validate_real_hosted_request_definer`]): a VOLATILE PL/pgSQL SECURITY
/// DEFINER owned by the schema owner, with the exact body (signed org only,
/// lock first, refuse while any intent is live or foreign), executable by the
/// request role alone and not by either worker login nor the gateway.
async fn validate_real_hosted_org_resource_ledger_clear(
    pool: &sqlx::AnyPool,
    names: &ah_platform_api::schema::PgNames,
    delivery_worker_role: &str,
    quoted_security_schema: &str,
) -> Result<()> {
    let gateway_role = ah_local_db::hosted_executor_gateway_role(&names.worker)
        .context("derive hosted executor gateway role")?;
    validate_real_hosted_request_definer(
        pool,
        names,
        "resource-ledger clearing function",
        &RequestDefinerSpec {
            function: ah_local_db::HOSTED_ORG_RESOURCE_LEDGER_CLEAR_FUNCTION,
            arguments: ah_local_db::HOSTED_ORG_RESOURCE_LEDGER_CLEAR_ARGUMENTS,
            result: ah_local_db::HOSTED_ORG_RESOURCE_LEDGER_CLEAR_RESULT,
            search_path: ah_local_db::HOSTED_ORG_RESOURCE_LEDGER_CLEAR_SEARCH_PATH,
            body: &ah_local_db::hosted_org_resource_ledger_clear_body(quoted_security_schema),
            language: "plpgsql",
            volatility: "v",
        },
        &names.request,
        &[delivery_worker_role, &gateway_role],
    )
    .await
}

/// A product tenant relation, the organization column its
/// `ah_tenant_isolation` policy is keyed by, and the column-level privileges
/// the request role holds on it.
#[derive(Clone, Copy)]
struct TenantRelation<'a> {
    table: &'a str,
    /// `org_id` everywhere except `resource_intents` and `resource_branches`,
    /// whose nullable `owner_org_id` makes a NULL-owner row match no signed
    /// organization.
    tenant_column: &'a str,
    /// The exact column ACL of the relation, as sorted comma-separated
    /// `column:PRIVILEGE` entries held directly and without grant option by
    /// the request role, with no other column grantee at all. Empty
    /// everywhere except `resource_branches` (`last_seen:UPDATE`) and
    /// `workspaces` (`team_id` and the enrollment columns); an empty value
    /// keeps the historical
    /// check (see [`validate_real_hosted_signed_request_tenant_relation`]).
    request_column_privileges: &'a str,
}

impl<'a> TenantRelation<'a> {
    const fn keyed_by_org_id(table: &'a str) -> Self {
        Self {
            table,
            tenant_column: "org_id",
            request_column_privileges: "",
        }
    }
}

/// The read the product background login (the delivery worker) holds on a
/// product tenant relation for a tenant-global background service (see
/// [`validate_real_hosted_signed_request_tenant_relation`]): exactly
/// [`WorkerAccess::table_privileges`], held directly and without grant
/// option, through one SELECT-only policy scoped to that login alone.
#[derive(Clone, Copy)]
struct WorkerAccess<'a> {
    /// The policy's name.
    policy: &'a str,
    /// Its `USING` expression, compared after
    /// [`normalize_owner_policy_expression`].
    policy_using: &'a str,
    /// The login's exact effective table privileges, sorted and
    /// comma-separated.
    table_privileges: &'a str,
}

/// The authority beyond the request role's that
/// [`validate_real_hosted_signed_request_tenant_relation`] admits on a relation:
/// the schema owner's (for a SECURITY DEFINER that reads or clears it) and the
/// background login's (for a tenant-global service). Both absent by default.
#[derive(Clone, Copy, Default)]
struct RelationAccess<'a> {
    owner: Option<OwnerAccess<'a>>,
    worker: Option<WorkerAccess<'a>>,
    /// The relation's rows each belong to one member: it carries, besides the
    /// tenant floor, exactly the RESTRICTIVE
    /// [`ah_local_db::HOSTED_HISTORY_OWNER_POLICY`] for every command, scoped
    /// to the request role alone, with the relation's owner predicate
    /// ([`ah_local_db::hosted_history_owner_predicate_of`]) as both `USING`
    /// and `WITH CHECK`: `owner_user_id = current_user_id()`, and on
    /// `conversations` also `owner_user_id = ''` (the chat history's sync
    /// state and content store, FSA12).
    member_owner: bool,
}

/// The background login's read of `workspaces` for the workspace feed's
/// commit sweep: SELECT of the enrolled workspaces that accepted a revision,
/// through [`ah_local_db::HOSTED_WORKSPACE_FEED_SWEEP_POLICY`].
const WORKSPACES_SWEEP_ACCESS: WorkerAccess<'static> = WorkerAccess {
    policy: ah_local_db::HOSTED_WORKSPACE_FEED_SWEEP_POLICY,
    policy_using: ah_local_db::HOSTED_WORKSPACE_FEED_SWEEP_POLICY_USING,
    table_privileges: "SELECT",
};

/// The authority the platform schema-owner role holds on a product tenant
/// relation because it owns a SECURITY DEFINER function that reads or clears
/// it (see [`validate_real_hosted_signed_request_tenant_relation`]).
#[derive(Clone, Copy)]
struct OwnerAccess<'a> {
    /// The owner-only, SELECT-only policy the function reads through, if any.
    policy: Option<&'a str>,
    /// That policy's `USING` expression as ah-migrate writes it. It is
    /// compared with the catalog's deparsed form after
    /// [`normalize_owner_policy_expression`] on both sides.
    policy_using: &'a str,
    /// The owner's exact direct table privileges, sorted and comma-separated.
    table_privileges: &'a str,
    /// The owner's exact direct column privileges, as sorted comma-separated
    /// `column:PRIVILEGE` entries.
    column_privileges: &'a str,
    /// The owner-only, UPDATE-only policy a function writes through, if any:
    /// both its `USING` and `WITH CHECK` are [`OwnerAccess::policy_using`].
    update_policy: Option<&'a str>,
}

/// Normalize a policy expression for comparison with its deparsed catalog
/// form: drop whitespace, parentheses and double quotes (PostgreSQL adds and
/// removes all three when it deparses), and the `public.` qualifier (it prints
/// one only when `public` is not on the session's `search_path`). The SQL side
/// of [`validate_real_hosted_signed_request_tenant_relation`] applies the same
/// transformation to `pg_get_expr`.
fn normalize_owner_policy_expression(expression: &str) -> String {
    expression
        .chars()
        .filter(|character| !character.is_whitespace() && !matches!(character, '(' | ')' | '"'))
        .collect::<String>()
        .replace("public.", "")
}

/// The schema owner's posture on `share_grants`: SELECT through the permalink
/// resolver's constant-`true` policy.
const SHARE_GRANTS_OWNER_ACCESS: OwnerAccess<'static> = OwnerAccess {
    policy: Some(ah_local_db::HOSTED_SHARE_GRANT_RESOLVER_POLICY),
    policy_using: "true",
    table_privileges: "SELECT",
    column_privileges: "",
    update_policy: None,
};

/// The schema owner's posture on `chat_org_installs`: SELECT through the
/// webhook install resolvers' constant-`true` policy.
const CHAT_ORG_INSTALLS_OWNER_ACCESS: OwnerAccess<'static> = OwnerAccess {
    policy: Some(ah_local_db::HOSTED_CHAT_INSTALL_RESOLVER_POLICY),
    policy_using: "true",
    table_privileges: "SELECT",
    column_privileges: "",
    update_policy: None,
};

/// The schema owner's posture on `resource_branches`, for the resource-ledger
/// clearing function: SELECT and DELETE (it reaches only the signed
/// organization's branches, through the tenant policy) and UPDATE of
/// `last_seen` only, which its `SELECT … FOR UPDATE` lock needs.
const RESOURCE_BRANCHES_OWNER_ACCESS: OwnerAccess<'static> = OwnerAccess {
    policy: None,
    policy_using: "",
    table_privileges: "DELETE,SELECT",
    column_privileges: "last_seen:UPDATE",
    update_policy: None,
};

/// The schema owner's posture on `login_requests`, for the executor gateway's
/// compute-order definers (AQ8): SELECT through the listing's constant-`true`
/// read policy, and UPDATE of `approval` alone through the recorder's
/// constant-`true` update policy. The definers' bodies are the boundary.
const LOGIN_REQUESTS_OWNER_ACCESS: OwnerAccess<'static> = OwnerAccess {
    policy: Some(ah_local_db::HOSTED_COMPUTE_ORDER_OWNER_READ_POLICY),
    policy_using: "true",
    table_privileges: "SELECT",
    column_privileges: "approval:UPDATE",
    update_policy: Some(ah_local_db::HOSTED_COMPUTE_ORDER_OWNER_UPDATE_POLICY),
};

/// Assert one relation of [`REAL_HOSTED_SIGNED_REQUEST_TENANT_TABLES`] carries
/// exactly the posture ah-migrate converges: ENABLE+FORCE RLS; exactly the
/// signed-org `ah_tenant_isolation` policy keyed by the relation's
/// [`TenantRelation::tenant_column`] and the gated, SELECT-only
/// `ah_maintenance_read` policy; the listed request privileges and nothing
/// more; maintenance SELECT only; no authority for either worker principal;
/// no other direct grantee; and, on every sequence the relation owns, no
/// non-owner authority beyond exactly `request_sequence_privileges`, held
/// directly and without grant option by the request role.
///
/// With `access.owner`, the platform schema-owner role that owns a SECURITY DEFINER
/// function reading or clearing the relation holds exactly
/// [`OwnerAccess::table_privileges`] and [`OwnerAccess::column_privileges`]
/// directly and without grant option (unless it owns the relation), and the
/// relation carries exactly one more policy when [`OwnerAccess::policy`] names
/// one: SELECT-only (no WITH CHECK), scoped to that role alone, with the
/// expected `USING` expression; and one more again when
/// [`OwnerAccess::update_policy`] names one: UPDATE-only, scoped to that role
/// alone, with that expression as both `USING` and `WITH CHECK`. Without it
/// the role holds nothing and no third policy is allowed.
///
/// With `access.worker`, the product background login (`delivery_worker_role`) holds
/// exactly [`WorkerAccess::table_privileges`] directly and without grant
/// option, through exactly one more policy: SELECT-only (no WITH CHECK),
/// scoped to that login alone, named [`WorkerAccess::policy`], with the
/// expected `USING` expression. Without it the login holds nothing (the
/// platform worker never holds anything either way).
///
/// With `access.member_owner`, the relation carries exactly one more policy:
/// the RESTRICTIVE [`ah_local_db::HOSTED_HISTORY_OWNER_POLICY`] for every
/// command, scoped to the request role alone, with the relation's owner
/// predicate ([`ah_local_db::hosted_history_owner_predicate_deparsed`]:
/// `owner_user_id = current_user_id()`, on `conversations` OR-ed with
/// `owner_user_id = ''`) as both `USING` and `WITH CHECK`.
/// Dropped, widened to PERMISSIVE (which would OR it into the floor), scoped
/// to another role or given another predicate, it refuses the boot: the
/// relation's rows would be readable across the members of an organization.
///
/// An empty `request_privileges` is the no-request-access mode used for
/// [`REAL_HOSTED_UNSERVED_TENANT_TABLES`]: besides no table privilege, no
/// role (the request role, a worker, PUBLIC or any other) may hold a column
/// privilege on the relation, since column grants sit outside the table ACL
/// the other checks inspect. With a non-empty set and an empty
/// [`TenantRelation::request_column_privileges`] this column check is
/// vacuous, so the signed-request relations are checked exactly as before.
/// A non-empty `request_column_privileges` makes it exact: the relation's
/// column ACL is precisely those entries, each held directly and without
/// grant option by the request role, and no other role holds any column
/// privilege.
/// The privileges the request login must hold on none of the hub HA
/// relations, as `has_table_privilege` spells them.
const HUB_HA_REFUSED_TABLE_PRIVILEGES: [&str; 7] = [
    "SELECT",
    "INSERT",
    "UPDATE",
    "DELETE",
    "TRUNCATE",
    "REFERENCES",
    "TRIGGER",
];

/// Assert that the request login holds no privilege on any of the hub HA
/// relations ([`ah_local_db::HOSTED_NO_REQUEST_ACCESS_HUB_HA_TABLES`], SEC-890;
/// class N of `specs/Hosted-Tenant-Isolation.md`), the posture `ah-migrate`
/// converges. Privileges are effective (`has_table_privilege`,
/// `has_any_column_privilege`), so a grant to PUBLIC or to a role the request
/// login inherits counts as well as a direct one, and a column grant counts
/// as well as a table grant. A missing relation is refused too, since the
/// migrations create it.
async fn validate_real_hosted_hub_ha_relations(
    pool: &sqlx::AnyPool,
    request_role: &str,
) -> Result<()> {
    for table in ah_local_db::HOSTED_NO_REQUEST_ACCESS_HUB_HA_TABLES {
        let refuse = |detail: String| -> anyhow::Error {
            anyhow::anyhow!(
                "real-hosted `{table}` posture is unsafe ({detail}); refusing production startup"
            )
        };
        let exists: bool =
            sqlx::query_scalar("SELECT to_regclass('public.' || quote_ident($1)) IS NOT NULL")
                .bind(table)
                .fetch_one(pool)
                .await
                .with_context(|| format!("look for {table}"))?;
        if !exists {
            return Err(refuse("the relation does not exist".to_string()));
        }
        let mut held = Vec::new();
        for privilege in HUB_HA_REFUSED_TABLE_PRIVILEGES {
            let holds: bool = sqlx::query_scalar(
                "SELECT has_table_privilege($1::name, \
                 ('public.' || quote_ident($2))::regclass::oid, $3)",
            )
            .bind(request_role)
            .bind(table)
            .bind(privilege)
            .fetch_one(pool)
            .await
            .with_context(|| format!("inspect the request login's {privilege} on {table}"))?;
            if holds {
                held.push(privilege.to_string());
            }
        }
        let holds_column: bool = sqlx::query_scalar(
            "SELECT has_any_column_privilege($1::name, \
             ('public.' || quote_ident($2))::regclass::oid, 'SELECT, INSERT, UPDATE, REFERENCES')",
        )
        .bind(request_role)
        .bind(table)
        .fetch_one(pool)
        .await
        .with_context(|| format!("inspect the request login's column privileges on {table}"))?;
        if holds_column {
            held.push("a column privilege".to_string());
        }
        if !held.is_empty() {
            return Err(refuse(format!(
                "the request login holds {}, expected nothing",
                held.join(", ")
            )));
        }
    }
    Ok(())
}

/// Assert that no role but `table`'s owner holds any table or column
/// privilege on it: the posture `ah-migrate` converges for the
/// [`REAL_HOSTED_UNSERVED_TENANTLESS_TABLES`]. A relation without a tenant
/// column has no row floor, so any grant would expose every organization's
/// rows; a missing relation is refused too, since the migrations create it.
async fn validate_real_hosted_unserved_tenantless_relation(
    pool: &sqlx::AnyPool,
    table: &str,
) -> Result<()> {
    let refuse = |detail: String| -> anyhow::Error {
        anyhow::anyhow!(
            "real-hosted `{table}` posture is unsafe ({detail}); refusing production startup"
        )
    };
    let grantees: Option<String> = sqlx::query_scalar(
        "SELECT COALESCE(string_agg(DISTINCT grantee.name, ',' ORDER BY grantee.name), '') \
         FROM pg_catalog.pg_class relation \
         LEFT JOIN LATERAL ( \
           SELECT CASE WHEN privilege.grantee = 0 THEN 'PUBLIC' \
                       ELSE pg_catalog.pg_get_userbyid(privilege.grantee)::text END AS name \
           FROM aclexplode(COALESCE(relation.relacl, \
                                    acldefault('r', relation.relowner))) privilege \
           WHERE privilege.grantee <> relation.relowner \
           UNION \
           SELECT CASE WHEN privilege.grantee = 0 THEN 'PUBLIC' \
                       ELSE pg_catalog.pg_get_userbyid(privilege.grantee)::text END \
           FROM pg_catalog.pg_attribute attribute \
           CROSS JOIN LATERAL aclexplode(attribute.attacl) privilege \
           WHERE attribute.attrelid = relation.oid \
             AND privilege.grantee <> relation.relowner \
         ) grantee ON true \
         WHERE relation.oid = to_regclass('public.' || quote_ident($1)) \
         GROUP BY relation.oid",
    )
    .bind(table)
    .fetch_optional(pool)
    .await
    .with_context(|| format!("inspect the grants on {table}"))?;
    let Some(grantees) = grantees else {
        return Err(refuse("the relation does not exist".to_string()));
    };
    if !grantees.is_empty() {
        return Err(refuse(format!(
            "[{grantees}] hold privileges on it, expected none but the owner"
        )));
    }
    Ok(())
}

async fn validate_real_hosted_signed_request_tenant_relation(
    pool: &sqlx::AnyPool,
    names: &ah_platform_api::schema::PgNames,
    delivery_worker_role: &str,
    relation: TenantRelation<'_>,
    request_privileges: &str,
    request_sequence_privileges: &str,
    access: RelationAccess<'_>,
) -> Result<()> {
    let RelationAccess {
        owner,
        worker,
        member_owner,
    } = access;
    let TenantRelation {
        table: tenant_table,
        tenant_column,
        request_column_privileges,
    } = relation;
    let relation_kind = if request_privileges.is_empty() {
        "no-request-access tenant relation"
    } else {
        "signed-request tenant relation"
    };
    let posture: Option<SignedRequestTenantRelationPosture> = sqlx::query_as(
        "SELECT relation.relrowsecurity, relation.relforcerowsecurity, \
           relation_owner.rolname NOT IN ($2, $3, $5, $6), \
           EXISTS (SELECT 1 FROM pg_catalog.pg_policy policy \
             WHERE policy.polrelid = relation.oid \
               AND policy.polname = 'ah_tenant_isolation' \
               AND policy.polcmd = '*' AND policy.polpermissive \
               AND policy.polroles = '{0}'::oid[] \
               AND translate(pg_get_expr(policy.polqual, policy.polrelid), ' ()', '') \
                   IN (format('%s::text=%s.current_org_id', $12, $4), \
                       format('%s=%s.current_org_id', $12, $4)) \
               AND translate(pg_get_expr(policy.polwithcheck, policy.polrelid), ' ()', '') \
                   IN (format('%s::text=%s.current_org_id', $12, $4), \
                       format('%s=%s.current_org_id', $12, $4))), \
           EXISTS (SELECT 1 FROM pg_catalog.pg_policy policy \
             WHERE policy.polrelid = relation.oid \
               AND policy.polname = 'ah_maintenance_read' \
               AND policy.polcmd = 'r' AND policy.polpermissive \
               AND policy.polroles = ARRAY[($5::name)::regrole::oid] \
               AND translate(pg_get_expr(policy.polqual, policy.polrelid), ' ()', '') \
                   = 'current_setting''ah.maintenance''::text,true=''on''::text' \
               AND policy.polwithcheck IS NULL), \
           (NOT $8 OR EXISTS (SELECT 1 FROM pg_catalog.pg_policy policy \
             WHERE policy.polrelid = relation.oid \
               AND policy.polname = $9 \
               AND policy.polcmd = 'r' AND policy.polpermissive \
               AND policy.polroles = ARRAY[($10::name)::regrole::oid] \
               AND regexp_replace(regexp_replace( \
                     pg_get_expr(policy.polqual, policy.polrelid), \
                     '[[:space:]()\"]', '', 'g'), 'public[.]', '', 'g') = $14 \
               AND policy.polwithcheck IS NULL)) \
             AND (NOT $21 OR EXISTS (SELECT 1 FROM pg_catalog.pg_policy policy \
               WHERE policy.polrelid = relation.oid \
                 AND policy.polname = $22 \
                 AND policy.polcmd = 'w' AND policy.polpermissive \
                 AND policy.polroles = ARRAY[($10::name)::regrole::oid] \
                 AND regexp_replace(regexp_replace( \
                       pg_get_expr(policy.polqual, policy.polrelid), \
                       '[[:space:]()\"]', '', 'g'), 'public[.]', '', 'g') = $14 \
                 AND regexp_replace(regexp_replace( \
                       pg_get_expr(policy.polwithcheck, policy.polrelid), \
                       '[[:space:]()\"]', '', 'g'), 'public[.]', '', 'g') = $14)) \
             AND (NOT $17 OR EXISTS (SELECT 1 FROM pg_catalog.pg_policy policy \
               WHERE policy.polrelid = relation.oid \
                 AND policy.polname = $18 \
                 AND policy.polcmd = 'r' AND policy.polpermissive \
                 AND policy.polroles = ARRAY[($3::name)::regrole::oid] \
                 AND regexp_replace(regexp_replace( \
                       pg_get_expr(policy.polqual, policy.polrelid), \
                       '[[:space:]()\"]', '', 'g'), 'public[.]', '', 'g') = $19 \
                 AND policy.polwithcheck IS NULL)) \
             AND (NOT $23 OR EXISTS (SELECT 1 FROM pg_catalog.pg_policy policy \
               WHERE policy.polrelid = relation.oid \
                 AND policy.polname = $24 \
                 AND policy.polcmd = '*' AND NOT policy.polpermissive \
                 AND policy.polroles = ARRAY[($2::name)::regrole::oid] \
                 AND translate(pg_get_expr(policy.polqual, policy.polrelid), ' ()', '') \
                     = $25 \
                 AND translate(pg_get_expr(policy.polwithcheck, policy.polrelid), ' ()', '') \
                     = $25)), \
           (SELECT COUNT(*) = 2 + CASE WHEN $8 THEN 1 ELSE 0 END \
                                + CASE WHEN $21 THEN 1 ELSE 0 END \
                                + CASE WHEN $17 THEN 1 ELSE 0 END \
                                + CASE WHEN $23 THEN 1 ELSE 0 END \
              FROM pg_catalog.pg_policy policy \
             WHERE policy.polrelid = relation.oid), \
           COALESCE((SELECT string_agg(privilege, ',' ORDER BY privilege) \
               FROM unnest(ARRAY['SELECT', 'INSERT', 'UPDATE', 'DELETE', 'TRUNCATE', \
                                 'REFERENCES', 'TRIGGER']) privilege \
               WHERE has_table_privilege($2, relation.oid, privilege)), '') = $7 \
             AND COALESCE((SELECT string_agg(privilege, ',' ORDER BY privilege) \
               FROM unnest(ARRAY['SELECT', 'INSERT', 'UPDATE', 'DELETE', 'TRUNCATE', \
                                 'REFERENCES', 'TRIGGER']) privilege \
               WHERE has_table_privilege($5, relation.oid, privilege)), '') = 'SELECT' \
             AND COALESCE((SELECT string_agg(privilege, ',' ORDER BY privilege) \
               FROM unnest(ARRAY['SELECT', 'INSERT', 'UPDATE', 'DELETE', 'TRUNCATE', \
                                 'REFERENCES', 'TRIGGER']) privilege \
               WHERE has_table_privilege($3, relation.oid, privilege)), '') = $20 \
             AND NOT has_table_privilege($6, relation.oid, \
               'SELECT, INSERT, UPDATE, DELETE, TRUNCATE, REFERENCES, TRIGGER'), \
           (SELECT COUNT(*) = cardinality(string_to_array($7, ',')) + 1 \
                              + cardinality(string_to_array($20, ',')) \
              FROM aclexplode(COALESCE( \
                relation.relacl, acldefault('r', relation.relowner))) privilege \
              WHERE privilege.grantee <> relation.relowner \
                AND privilege.grantee <> ($10::name)::regrole::oid) \
             AND (relation.relowner = ($10::name)::regrole::oid \
               OR COALESCE((SELECT string_agg(privilege.privilege_type, ',' \
                                              ORDER BY privilege.privilege_type) \
                   FROM aclexplode(COALESCE( \
                     relation.relacl, acldefault('r', relation.relowner))) privilege \
                   WHERE privilege.grantee = ($10::name)::regrole::oid), '') = $15) \
             AND COALESCE((SELECT string_agg(privilege.privilege_type, ',' \
                                             ORDER BY privilege.privilege_type) \
                 FROM aclexplode(COALESCE( \
                   relation.relacl, acldefault('r', relation.relowner))) privilege \
                 WHERE privilege.grantee = ($3::name)::regrole::oid), '') = $20 \
             AND NOT EXISTS (SELECT 1 \
               FROM aclexplode(COALESCE( \
                 relation.relacl, acldefault('r', relation.relowner))) privilege \
               WHERE privilege.grantee <> relation.relowner \
                 AND (privilege.is_grantable \
                      OR privilege.grantee NOT IN (($2::name)::regrole::oid, \
                                                   ($5::name)::regrole::oid, \
                                                   ($10::name)::regrole::oid, \
                                                   CASE WHEN $17 \
                                                     THEN ($3::name)::regrole::oid \
                                                     ELSE ($2::name)::regrole::oid END))), \
           NOT EXISTS (SELECT 1 \
             FROM pg_catalog.pg_depend dependency \
             JOIN pg_catalog.pg_class sequence ON sequence.oid = dependency.objid \
             WHERE dependency.classid = 'pg_catalog.pg_class'::regclass \
               AND dependency.refclassid = 'pg_catalog.pg_class'::regclass \
               AND dependency.refobjid = relation.oid \
               AND dependency.deptype IN ('a', 'i') \
               AND sequence.relkind = 'S' \
               AND (COALESCE((SELECT string_agg(privilege.privilege_type, ',' \
                                                ORDER BY privilege.privilege_type) \
                     FROM aclexplode(COALESCE( \
                       sequence.relacl, acldefault('s', sequence.relowner))) privilege \
                     WHERE privilege.grantee <> sequence.relowner), '') <> $11 \
                 OR EXISTS (SELECT 1 \
                   FROM aclexplode(COALESCE( \
                     sequence.relacl, acldefault('s', sequence.relowner))) privilege \
                   WHERE privilege.grantee <> sequence.relowner \
                     AND (privilege.is_grantable \
                          OR privilege.grantee <> ($2::name)::regrole::oid)))), \
           ($7 <> '' AND $13 = '' AND $16 = '') OR ( \
             COALESCE((SELECT string_agg(attribute.attname::text || ':' \
                                           || privilege.privilege_type, ',' \
                                         ORDER BY attribute.attname::text || ':' \
                                           || privilege.privilege_type) \
               FROM pg_catalog.pg_attribute attribute \
               CROSS JOIN LATERAL aclexplode(attribute.attacl) privilege \
               WHERE attribute.attrelid = relation.oid \
                 AND privilege.grantee = ($2::name)::regrole::oid), '') = $13 \
             AND (relation.relowner = ($10::name)::regrole::oid \
               OR COALESCE((SELECT string_agg(attribute.attname::text || ':' \
                                             || privilege.privilege_type, ',' \
                                           ORDER BY attribute.attname::text || ':' \
                                             || privilege.privilege_type) \
                 FROM pg_catalog.pg_attribute attribute \
                 CROSS JOIN LATERAL aclexplode(attribute.attacl) privilege \
                 WHERE attribute.attrelid = relation.oid \
                   AND privilege.grantee = ($10::name)::regrole::oid), '') = $16) \
             AND NOT EXISTS (SELECT 1 \
               FROM pg_catalog.pg_attribute attribute \
               CROSS JOIN LATERAL aclexplode(attribute.attacl) privilege \
               WHERE attribute.attrelid = relation.oid \
                 AND privilege.grantee <> relation.relowner \
                 AND (privilege.is_grantable \
                      OR privilege.grantee NOT IN (($2::name)::regrole::oid, \
                                                   ($10::name)::regrole::oid)))) \
         FROM pg_catalog.pg_class relation \
         JOIN pg_catalog.pg_namespace namespace ON namespace.oid = relation.relnamespace \
         JOIN pg_catalog.pg_roles relation_owner ON relation_owner.oid = relation.relowner \
         WHERE namespace.nspname = 'public' AND relation.relname = $1 \
           AND relation.relkind IN ('r', 'p')",
    )
    .bind(tenant_table)
    .bind(&names.request)
    .bind(delivery_worker_role)
    .bind(&names.sec_schema)
    .bind(&names.maintenance)
    .bind(&names.worker)
    .bind(request_privileges)
    .bind(owner.and_then(|owner| owner.policy).is_some())
    .bind(owner.and_then(|owner| owner.policy).unwrap_or(""))
    .bind(&names.owner)
    .bind(request_sequence_privileges)
    .bind(tenant_column)
    .bind(request_column_privileges)
    .bind(owner.map_or_else(String::new, |owner| {
        normalize_owner_policy_expression(owner.policy_using)
    }))
    .bind(owner.map_or("", |owner| owner.table_privileges))
    .bind(owner.map_or("", |owner| owner.column_privileges))
    .bind(worker.is_some())
    .bind(worker.map_or("", |worker| worker.policy))
    .bind(worker.map_or_else(String::new, |worker| {
        normalize_owner_policy_expression(worker.policy_using)
    }))
    .bind(worker.map_or("", |worker| worker.table_privileges))
    .bind(owner.and_then(|owner| owner.update_policy).is_some())
    .bind(owner.and_then(|owner| owner.update_policy).unwrap_or(""))
    .bind(member_owner)
    .bind(ah_local_db::HOSTED_HISTORY_OWNER_POLICY)
    .bind(
        ah_local_db::hosted_history_owner_predicate_deparsed(tenant_table, &names.sec_schema)
            .unwrap_or_default(),
    )
    .fetch_optional(pool)
    .await
    .with_context(|| format!("inspect {relation_kind} posture for {tenant_table}"))?;
    let Some((
        rls,
        forced,
        owner_safe,
        tenant_policy,
        maintenance_policy,
        resolver_policy,
        exact_policy_set,
        grants,
        exact_acl,
        sequence_acl,
        column_acl,
    )) = posture
    else {
        anyhow::bail!(
            "real-hosted {relation_kind} `{tenant_table}` is absent; refusing production startup"
        );
    };
    if !(rls
        && forced
        && owner_safe
        && tenant_policy
        && maintenance_policy
        && resolver_policy
        && exact_policy_set
        && grants
        && exact_acl
        && sequence_acl
        && column_acl)
    {
        anyhow::bail!(
            "real-hosted {relation_kind} `{tenant_table}` lacks exact forced-RLS \
             policies/grants (rls={rls}, forced={forced}, owner_safe={owner_safe}, \
             tenant_policy={tenant_policy}, maintenance_policy={maintenance_policy}, \
             resolver_policy={resolver_policy}, exact_policy_set={exact_policy_set}, \
             grants={grants}, exact_acl={exact_acl}, sequence_acl={sequence_acl}, \
             column_acl={column_acl}); refusing production startup"
        );
    }
    Ok(())
}

/// The posture probe of one product relation that a single principal kind
/// serves: RLS enabled and forced, an owner that is no serving or worker
/// principal ($2 request, $3 delivery worker, $4 maintenance, $5 platform
/// worker), the policy set as `name|command|kind|roles|USING|WITH CHECK`
/// with spaces and parentheses removed, the request role's and the
/// maintenance role's effective table privileges, whether either worker
/// holds anything, the direct table ACL and the column ACL. Shared by the
/// vault ([`validate_real_hosted_vault_relation`]) and badge
/// ([`validate_real_hosted_badge_relation`]) checks; `$1` is the relation.
const RELATION_POSTURE_SQL: &str = "SELECT relation.relrowsecurity, relation.relforcerowsecurity, \
           relation_owner.rolname NOT IN ($2, $3, $4, $5), \
           COALESCE((SELECT string_agg(entry, ',' ORDER BY entry COLLATE \"C\") FROM ( \
             SELECT policy.polname::text || '|' || policy.polcmd::text || '|' \
               || CASE WHEN policy.polpermissive THEN 'permissive' ELSE 'restrictive' END \
               || '|' || (SELECT string_agg(CASE WHEN policy_role = 0 THEN 'public' \
                                               ELSE pg_get_userbyid(policy_role)::text END, \
                                            ';' ORDER BY policy_role) \
                          FROM unnest(policy.polroles) policy_role) \
               || '|' || COALESCE(translate(pg_get_expr(policy.polqual, policy.polrelid), \
                                            ' ()', ''), '-') \
               || '|' || COALESCE(translate(pg_get_expr(policy.polwithcheck, policy.polrelid), \
                                            ' ()', ''), '-') AS entry \
             FROM pg_catalog.pg_policy policy WHERE policy.polrelid = relation.oid) policies), ''), \
           COALESCE((SELECT string_agg(privilege, ',' ORDER BY privilege COLLATE \"C\") \
               FROM unnest(ARRAY['SELECT', 'INSERT', 'UPDATE', 'DELETE', 'TRUNCATE', \
                                 'REFERENCES', 'TRIGGER']) privilege \
               WHERE has_table_privilege($2, relation.oid, privilege)), ''), \
           COALESCE((SELECT string_agg(privilege, ',' ORDER BY privilege COLLATE \"C\") \
               FROM unnest(ARRAY['SELECT', 'INSERT', 'UPDATE', 'DELETE', 'TRUNCATE', \
                                 'REFERENCES', 'TRIGGER']) privilege \
               WHERE has_table_privilege($4, relation.oid, privilege)), ''), \
           has_table_privilege($3, relation.oid, \
               'SELECT, INSERT, UPDATE, DELETE, TRUNCATE, REFERENCES, TRIGGER') \
             OR has_any_column_privilege($3, relation.oid, 'SELECT, INSERT, UPDATE, REFERENCES') \
             OR has_table_privilege($5, relation.oid, \
               'SELECT, INSERT, UPDATE, DELETE, TRUNCATE, REFERENCES, TRIGGER') \
             OR has_any_column_privilege($5, relation.oid, 'SELECT, INSERT, UPDATE, REFERENCES'), \
           COALESCE((SELECT string_agg(entry, ',' ORDER BY entry COLLATE \"C\") FROM ( \
             SELECT CASE WHEN privilege.grantee = 0 THEN 'public' \
                         ELSE pg_get_userbyid(privilege.grantee)::text END \
               || ':' || privilege.privilege_type \
               || CASE WHEN privilege.is_grantable THEN '*' ELSE '' END AS entry \
             FROM aclexplode(COALESCE(relation.relacl, \
                                      acldefault('r', relation.relowner))) privilege \
             WHERE privilege.grantee <> relation.relowner) grants), ''), \
           COALESCE((SELECT string_agg(entry, ',' ORDER BY entry COLLATE \"C\") FROM ( \
             SELECT attribute.attname::text || ':' \
               || CASE WHEN privilege.grantee = 0 THEN 'public' \
                       ELSE pg_get_userbyid(privilege.grantee)::text END \
               || ':' || privilege.privilege_type \
               || CASE WHEN privilege.is_grantable THEN '*' ELSE '' END AS entry \
             FROM pg_catalog.pg_attribute attribute \
             CROSS JOIN LATERAL aclexplode(attribute.attacl) privilege \
             WHERE attribute.attrelid = relation.oid \
               AND privilege.grantee <> relation.relowner) columns), '') \
         FROM pg_catalog.pg_class relation \
         JOIN pg_catalog.pg_namespace namespace ON namespace.oid = relation.relnamespace \
         JOIN pg_catalog.pg_roles relation_owner ON relation_owner.oid = relation.relowner \
         WHERE namespace.nspname = 'public' AND relation.relname = $1 \
           AND relation.relkind IN ('r', 'p')";

/// Text columns returned by the vault relation posture probe: RLS enabled,
/// RLS forced, safe owner, the policy set, the request role's and the
/// maintenance role's effective table privileges, whether either worker
/// principal holds anything, the direct table ACL and the column ACL (see
/// [`validate_real_hosted_vault_relation`]).
type VaultRelationPosture = (
    bool,
    bool,
    bool,
    String,
    String,
    String,
    bool,
    String,
    String,
);

/// Assert one vault-sync relation carries exactly the posture ah-migrate
/// converges for it (`converge_vault_relations` in
/// `crates/ah-migrate/src/lib.rs`, from the shared
/// [`ah_local_db::HOSTED_VAULT_RELATIONS`]):
///
/// * ENABLE + FORCE row-level security, and an owner that is no serving or
///   worker principal;
/// * exactly these policies, compared as `name|command|kind|roles|USING|WITH
///   CHECK` with each expression's spaces and parentheses removed: the gated,
///   SELECT-only `ah_maintenance_read` policy for maintenance; for a personal
///   relation the PUBLIC `ah_user_isolation` policy keyed on
///   `user_id = current_user_id()`; for an organization relation the PUBLIC
///   `ah_tenant_isolation` policy keyed on `org_id`, plus each RESTRICTIVE
///   owner policy scoped to the request role alone;
/// * the request role's effective table privileges are exactly the
///   relation's, maintenance's exactly SELECT, and neither the platform
///   worker nor the delivery worker holds any table or column privilege;
/// * the direct table ACL is exactly those grants, without grant option, and
///   no other grantee (PUBLIC included); the column ACL is exactly the request
///   role's UPDATE of the relation's listed columns, without grant option.
async fn validate_real_hosted_vault_relation(
    pool: &sqlx::AnyPool,
    names: &ah_platform_api::schema::PgNames,
    delivery_worker_role: &str,
    relation: ah_local_db::HostedVaultRelation,
) -> Result<()> {
    let table = relation.table;
    let posture: Option<VaultRelationPosture> = sqlx::query_as(RELATION_POSTURE_SQL)
        .bind(table)
        .bind(&names.request)
        .bind(delivery_worker_role)
        .bind(&names.maintenance)
        .bind(&names.worker)
        .fetch_optional(pool)
        .await
        .with_context(|| format!("inspect vault relation posture for {table}"))?;
    let Some((
        rls,
        forced,
        owner_safe,
        policies,
        request_privileges,
        maintenance_privileges,
        worker_authority,
        table_acl,
        column_acl,
    )) = posture
    else {
        anyhow::bail!(
            "real-hosted vault relation `{table}` is absent; refusing production startup"
        );
    };

    let expected = expected_vault_relation_posture(names, relation);
    // A text `org_id` deparses without its no-op `::text` cast; accept both
    // spellings of the tenant predicate, exactly as the other relation checks.
    let policies = policies.replace("org_id::text=", "org_id=");
    let mismatches: Vec<String> = [
        ("rls", rls.to_string(), "true".to_string()),
        ("forced", forced.to_string(), "true".to_string()),
        ("owner_safe", owner_safe.to_string(), "true".to_string()),
        ("policies", policies, expected.policies),
        (
            "request_privileges",
            request_privileges,
            expected.request_privileges,
        ),
        (
            "maintenance_privileges",
            maintenance_privileges,
            "SELECT".to_string(),
        ),
        (
            "worker_authority",
            worker_authority.to_string(),
            "false".to_string(),
        ),
        ("table_acl", table_acl, expected.table_acl),
        ("column_acl", column_acl, expected.column_acl),
    ]
    .into_iter()
    .filter(|(_, actual, wanted)| actual != wanted)
    .map(|(field, actual, wanted)| format!("{field}={actual:?} (expected {wanted:?})"))
    .collect();
    if !mismatches.is_empty() {
        anyhow::bail!(
            "real-hosted vault relation `{table}` lacks its exact forced-RLS posture ({}); \
             refusing production startup",
            mismatches.join("; ")
        );
    }
    Ok(())
}

/// Assert one badge relation ([`ah_local_db::HOSTED_BADGE_RELATIONS`],
/// `specs/Hosted-Tenant-Isolation.md` class B) carries exactly the posture
/// `converge_badge_service` in `crates/ah-migrate/src/lib.rs` gives it:
///
/// * ENABLE + FORCE row-level security, and an owner that is no serving or
///   worker principal;
/// * exactly three policies: the gated, SELECT-only `ah_maintenance_read`;
///   the PUBLIC floor of its scope (`ah_tenant_isolation` on `org_id`, or
///   `ah_user_isolation` on `user_id`); and the badge service role's
///   constant-`true` `ah_badge_service`;
/// * the request role holds no table or column privilege at all (the badge
///   role's privileges do not reach it: its membership has no INHERIT),
///   maintenance exactly SELECT, and neither worker anything;
/// * the direct table ACL is exactly the badge role's privileges and
///   maintenance's SELECT, without grant option, and there is no column ACL.
async fn validate_real_hosted_badge_relation(
    pool: &sqlx::AnyPool,
    names: &ah_platform_api::schema::PgNames,
    delivery_worker_role: &str,
    badge_role: &str,
    relation: ah_local_db::HostedBadgeRelation,
) -> Result<()> {
    let table = relation.table;
    let posture: Option<VaultRelationPosture> = sqlx::query_as(RELATION_POSTURE_SQL)
        .bind(table)
        .bind(&names.request)
        .bind(delivery_worker_role)
        .bind(&names.maintenance)
        .bind(&names.worker)
        .fetch_optional(pool)
        .await
        .with_context(|| format!("inspect badge relation posture for {table}"))?;
    let Some((
        rls,
        forced,
        owner_safe,
        policies,
        request_privileges,
        maintenance_privileges,
        worker_authority,
        table_acl,
        column_acl,
    )) = posture
    else {
        anyhow::bail!(
            "real-hosted badge relation `{table}` is absent; refusing production startup"
        );
    };
    let sec = &names.sec_schema;
    let maintenance_expr = "current_setting'ah.maintenance'::text,true='on'::text";
    let floor = match relation.scope {
        ah_local_db::HostedBadgeScope::Org => {
            let expr = format!("org_id={sec}.current_org_id");
            format!("ah_tenant_isolation|*|permissive|public|{expr}|{expr}")
        }
        ah_local_db::HostedBadgeScope::User => {
            let expr = format!("user_id={sec}.current_user_id");
            format!(
                "{}|*|permissive|public|{expr}|{expr}",
                ah_local_db::HOSTED_VAULT_USER_POLICY
            )
        }
    };
    let mut expected_policies = [
        format!(
            "ah_maintenance_read|r|permissive|{}|{maintenance_expr}|-",
            names.maintenance
        ),
        floor,
        format!(
            "{}|*|permissive|{badge_role}|true|true",
            ah_local_db::HOSTED_BADGE_SERVICE_POLICY
        ),
    ];
    expected_policies.sort();
    let mut expected_acl: Vec<String> = relation
        .service_privileges
        .split(", ")
        .map(|privilege| format!("{badge_role}:{privilege}"))
        .collect();
    expected_acl.push(format!("{}:SELECT", names.maintenance));
    expected_acl.sort();
    let policies = policies.replace("org_id::text=", "org_id=");
    let mismatches: Vec<String> = [
        ("rls", rls.to_string(), "true".to_string()),
        ("forced", forced.to_string(), "true".to_string()),
        ("owner_safe", owner_safe.to_string(), "true".to_string()),
        ("policies", policies, expected_policies.join(",")),
        ("request_privileges", request_privileges, String::new()),
        (
            "maintenance_privileges",
            maintenance_privileges,
            "SELECT".to_string(),
        ),
        (
            "worker_authority",
            worker_authority.to_string(),
            "false".to_string(),
        ),
        ("table_acl", table_acl, expected_acl.join(",")),
        ("column_acl", column_acl, String::new()),
    ]
    .into_iter()
    .filter(|(_, actual, wanted)| actual != wanted)
    .map(|(field, actual, wanted)| format!("{field}={actual:?} (expected {wanted:?})"))
    .collect();
    if !mismatches.is_empty() {
        anyhow::bail!(
            "real-hosted badge relation `{table}` lacks its exact posture ({}); refusing \
             production startup",
            mismatches.join("; ")
        );
    }
    Ok(())
}

/// Assert the badge service role (`specs/Hosted-Tenant-Isolation.md`, class
/// B) is what `badge_service_role_sql` in `crates/ah-migrate/src/lib.rs`
/// converges: NOLOGIN, NOINHERIT, no privileged attribute, no parent role,
/// owning nothing, and with exactly one member edge besides PostgreSQL 16's
/// implicit superuser-granted creator edge: the request role, with SET but
/// neither INHERIT nor ADMIN. A request role that inherited the badge role's
/// privileges would reach the badge relations from every request statement,
/// which is exactly what the class forbids.
///
/// The role must also hold nothing outside the badge relations
/// ([`ah_local_db::HOSTED_BADGE_RELATIONS`]): no table, view, sequence or
/// column privilege on any other relation, in any schema, and no default
/// privilege that would grant it one on a relation created later. Every
/// statement the badge service runs as the role (`SET ROLE`) would otherwise
/// carry that privilege across every organization, past the signed
/// transaction that bounds the rest of the hosted plane (the badge path
/// lists a user's sessions in each organization's own signed transaction,
/// never as the role). Its policies and grants on the five relations are
/// [`validate_real_hosted_badge_relation`]'s.
async fn validate_real_hosted_badge_service_role(
    pool: &sqlx::AnyPool,
    names: &ah_platform_api::schema::PgNames,
    badge_role: &str,
) -> Result<()> {
    let badge_tables = ah_local_db::HOSTED_BADGE_RELATIONS
        .iter()
        .map(|relation| relation.table)
        .collect::<Vec<_>>()
        .join(",");
    let posture: Option<(bool, bool, bool, String, String)> = sqlx::query_as(
        "SELECT NOT badge.rolcanlogin AND NOT badge.rolinherit AND NOT badge.rolsuper \
                  AND NOT badge.rolcreatedb AND NOT badge.rolcreaterole \
                  AND NOT badge.rolreplication AND NOT badge.rolbypassrls, \
                NOT EXISTS (SELECT 1 FROM pg_catalog.pg_auth_members membership \
                            WHERE membership.member = badge.oid), \
                NOT EXISTS (SELECT 1 FROM pg_catalog.pg_class WHERE relowner = badge.oid) \
                  AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_proc WHERE proowner = badge.oid) \
                  AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_namespace \
                                  WHERE nspowner = badge.oid), \
                COALESCE((SELECT string_agg(member.rolname::text || ':' \
                    || membership.admin_option::text || ':' \
                    || membership.inherit_option::text || ':' \
                    || membership.set_option::text, ',' ORDER BY member.rolname) \
                  FROM pg_catalog.pg_auth_members membership \
                  JOIN pg_catalog.pg_roles member ON member.oid = membership.member \
                  JOIN pg_catalog.pg_roles grantor ON grantor.oid = membership.grantor \
                  WHERE membership.roleid = badge.oid \
                    AND NOT (membership.admin_option AND NOT membership.inherit_option \
                             AND NOT membership.set_option AND grantor.rolsuper)), ''), \
                COALESCE((SELECT string_agg(entry, ',' ORDER BY entry COLLATE \"C\") FROM ( \
                  SELECT namespace.nspname::text || '.' || relation.relname::text || ':' \
                    || privilege.privilege_type AS entry \
                    FROM pg_catalog.pg_class relation \
                    JOIN pg_catalog.pg_namespace namespace \
                      ON namespace.oid = relation.relnamespace \
                    CROSS JOIN LATERAL aclexplode(relation.relacl) privilege \
                    WHERE privilege.grantee = badge.oid \
                      AND NOT (namespace.nspname = 'public' \
                               AND relation.relname::text \
                                   = ANY (string_to_array($2, ','))) \
                  UNION ALL \
                  SELECT namespace.nspname::text || '.' || relation.relname::text || '.' \
                    || attribute.attname::text || ':' || privilege.privilege_type \
                    FROM pg_catalog.pg_attribute attribute \
                    JOIN pg_catalog.pg_class relation ON relation.oid = attribute.attrelid \
                    JOIN pg_catalog.pg_namespace namespace \
                      ON namespace.oid = relation.relnamespace \
                    CROSS JOIN LATERAL aclexplode(attribute.attacl) privilege \
                    WHERE privilege.grantee = badge.oid \
                  UNION ALL \
                  SELECT 'default:' || defaults.defaclobjtype::text || ':' \
                    || privilege.privilege_type \
                    FROM pg_catalog.pg_default_acl defaults \
                    CROSS JOIN LATERAL aclexplode(defaults.defaclacl) privilege \
                    WHERE privilege.grantee = badge.oid) outside), '') \
         FROM pg_catalog.pg_roles badge WHERE badge.rolname = $1",
    )
    .bind(badge_role)
    .bind(&badge_tables)
    .fetch_optional(pool)
    .await
    .context("inspect the badge service role")?;
    let Some((safe_bits, no_parents, owns_nothing, members, outside_privileges)) = posture else {
        anyhow::bail!(
            "real-hosted badge service role `{badge_role}` is absent; refusing production startup"
        );
    };
    let expected_members = format!("{}:false:false:true", names.request);
    if !(safe_bits
        && no_parents
        && owns_nothing
        && members == expected_members
        && outside_privileges.is_empty())
    {
        anyhow::bail!(
            "real-hosted badge service role `{badge_role}` drifted (safe_bits={safe_bits}, \
             no_parents={no_parents}, owns_nothing={owns_nothing}, members={members:?}, \
             expected members {expected_members:?}, privileges outside the badge relations \
             {outside_privileges:?}, expected none); refusing production startup"
        );
    }
    Ok(())
}

/// The textual posture [`validate_real_hosted_vault_relation`] compares with.
struct ExpectedVaultRelationPosture {
    policies: String,
    request_privileges: String,
    table_acl: String,
    column_acl: String,
}

/// Render the posture ah-migrate converges for `relation`, in the probe's
/// textual form (entries sorted bytewise, as the probe sorts them with the
/// `C` collation).
fn expected_vault_relation_posture(
    names: &ah_platform_api::schema::PgNames,
    relation: ah_local_db::HostedVaultRelation,
) -> ExpectedVaultRelationPosture {
    let sec = &names.sec_schema;
    let owner_expr = format!("user_id={sec}.current_user_id");
    let maintenance_expr = "current_setting'ah.maintenance'::text,true='on'::text";
    let mut policies = vec![format!(
        "ah_maintenance_read|r|permissive|{}|{maintenance_expr}|-",
        names.maintenance
    )];
    match relation.scope {
        ah_local_db::HostedVaultScope::User => policies.push(format!(
            "{}|*|permissive|public|{owner_expr}|{owner_expr}",
            ah_local_db::HOSTED_VAULT_USER_POLICY
        )),
        ah_local_db::HostedVaultScope::Org => {
            let org_expr = format!("org_id={sec}.current_org_id");
            policies.push(format!(
                "ah_tenant_isolation|*|permissive|public|{org_expr}|{org_expr}"
            ));
        }
    }
    for (name, command) in relation.owner_policies {
        let using = if command.has_using() {
            owner_expr.as_str()
        } else {
            "-"
        };
        policies.push(format!(
            "{name}|{}|restrictive|{}|{using}|{owner_expr}",
            command.polcmd(),
            names.request
        ));
    }
    policies.sort();

    let mut request_privileges: Vec<&str> = relation.request_privileges.split(", ").collect();
    request_privileges.sort_unstable();
    let mut table_acl: Vec<String> = request_privileges
        .iter()
        .map(|privilege| format!("{}:{privilege}", names.request))
        .collect();
    table_acl.push(format!("{}:SELECT", names.maintenance));
    table_acl.sort();
    let mut column_acl: Vec<String> = relation
        .request_update_columns
        .iter()
        .map(|column| format!("{column}:{}:UPDATE", names.request))
        .collect();
    column_acl.sort();

    ExpectedVaultRelationPosture {
        policies: policies.join(","),
        request_privileges: request_privileges.join(","),
        table_acl: table_acl.join(","),
        column_acl: column_acl.join(","),
    }
}

/// Prove that the prepared worker catalog grants an explicit, auditable
/// cross-org path for the tenant-global loops ported in this slice.
/// A successful empty scan under ordinary forced RLS is not sufficient: that
/// would silently disable the loops while making startup look healthy.
async fn validate_real_hosted_ported_background_worker(
    pool: &sqlx::AnyPool,
    worker_role: &str,
) -> Result<()> {
    for table in REAL_HOSTED_PORTED_WORKER_RLS_TABLES {
        let policy_present: bool = sqlx::query_scalar(
            "SELECT EXISTS ( \
               SELECT 1 FROM pg_policy p \
               WHERE p.polrelid = to_regclass($1) \
                 AND ($2::name)::regrole::oid = ANY(p.polroles) \
                 AND p.polpermissive AND p.polcmd = '*' \
                 AND COALESCE(pg_get_expr(p.polqual, p.polrelid), '') IN ('true', '(true)') \
                 AND COALESCE(pg_get_expr(p.polwithcheck, p.polrelid), '') IN ('true', '(true)') \
             )",
        )
        .bind(*table)
        .bind(worker_role)
        .fetch_one(pool)
        .await
        .with_context(|| format!("inspect worker policy for {table}"))?;
        if !policy_present {
            anyhow::bail!(
                "real-hosted background table `{table}` lacks an explicit ALL/USING true/WITH CHECK true policy for worker role `{worker_role}`; refusing empty forced-RLS scans"
            );
        }

        // Also force relation lookup and the concrete SELECT grant before any
        // detached task can start and hide failures in a retry loop.
        sqlx::query(&format!("SELECT 1 FROM {table} LIMIT 1"))
            .execute(pool)
            .await
            .with_context(|| format!("probe worker SELECT on {table}"))?;
    }
    for table in REAL_HOSTED_PORTED_WORKER_NON_RLS_TABLES {
        sqlx::query(&format!("SELECT 1 FROM {table} LIMIT 1"))
            .execute(pool)
            .await
            .with_context(|| format!("probe worker SELECT on non-RLS relation {table}"))?;
    }
    Ok(())
}

/// The file a SQLite `database_path` names (`/path/db.sqlite`,
/// `sqlite:/path/db.sqlite`, `sqlite:///path/db.sqlite?mode=rwc`), or `None`
/// for an in-memory or PostgreSQL database — nothing another process could
/// open.
fn sqlite_database_file(database_path: &str) -> Option<std::path::PathBuf> {
    let trimmed = database_path.trim();
    if trimmed.is_empty()
        || trimmed == ":memory:"
        || trimmed.starts_with("postgres:")
        || trimmed.starts_with("postgresql:")
    {
        return None;
    }
    let path = trimmed
        .strip_prefix("sqlite://")
        .or_else(|| trimmed.strip_prefix("sqlite:"))
        .unwrap_or(trimmed);
    let path = path.split('?').next().unwrap_or(path);
    (!path.is_empty() && path != ":memory:").then(|| std::path::PathBuf::from(path))
}

fn background_database_path(config: &ServerConfig, real_hosted: bool) -> Result<&str> {
    if real_hosted {
        config.platform.worker_database_url.as_deref().ok_or_else(|| {
            anyhow::anyhow!("real-hosted dependency construction requires AH_WORKER_DATABASE_URL")
        })
    } else {
        Ok(&config.database_path)
    }
}

/// Construct enrollment state for the selected deployment mode.
///
/// Local/OSS servers retain the ephemeral developer identity. A real hosted
/// server is stricter: no shared CA configuration means the enrollment routes
/// stay disabled, a partial configuration refuses boot, and a complete
/// configuration loads one replica-stable issuer plus a token signer derived
/// from the hosted JWT secret.
async fn build_enrollment_service(
    config: &ServerConfig,
    db: Arc<Database>,
) -> Result<Option<crate::enrollment::EnrollmentService>> {
    let real_hosted = matches!(
        config.deployment_mode,
        crate::config::DeploymentMode::MultiTenant
    ) && config.platform.enabled
        && !config.platform.local_identity_fixtures_enabled
        && crate::config::is_postgres(&config.database_path);

    if !real_hosted {
        return Ok(Some(
            crate::enrollment::EnrollmentService::new_for_tests(db)
                .with_svid_lifetime_secs(config.platform.executor_svid_lifetime_secs()),
        ));
    }

    let cert_path = config.platform.executor_svid_ca_cert_path.as_ref();
    let key_path = config.platform.executor_svid_ca_key_path.as_ref();
    let trust_domain = config.platform.executor_trust_domain.as_deref();
    match (cert_path, key_path, trust_domain) {
        (None, None, None) => {
            tracing::info!(
                "hosted executor enrollment disabled: no shared SVID CA/trust domain configured"
            );
            Ok(None)
        }
        (Some(cert_path), Some(key_path), Some(trust_domain))
            if !trust_domain.trim().is_empty() =>
        {
            let jwt_secret = config.jwt_secret.as_deref().ok_or_else(|| {
                anyhow::anyhow!(
                    "hosted executor enrollment requires the already-mandatory AH_JWT_SECRET"
                )
            })?;
            let cert_pem = tokio::fs::read_to_string(cert_path).await.with_context(|| {
                format!(
                    "read hosted executor CA certificate {}",
                    cert_path.display()
                )
            })?;
            let key_pem = tokio::fs::read_to_string(key_path)
                .await
                .with_context(|| format!("read hosted executor CA key {}", key_path.display()))?;
            let service = crate::enrollment::EnrollmentService::new_for_hosted(
                db,
                jwt_secret.as_bytes(),
                &cert_pem,
                &key_pem,
                trust_domain,
            )?;
            tracing::info!(
                ca_cert = %cert_path.display(),
                trust_domain,
                "hosted executor enrollment enabled with replica-stable identity"
            );
            Ok(Some(service.with_svid_lifetime_secs(
                config.platform.executor_svid_lifetime_secs(),
            )))
        }
        _ => anyhow::bail!(
            "hosted executor enrollment configuration is partial: set all of \
             AH_EXECUTOR_SVID_CA_CERT_FILE, AH_EXECUTOR_SVID_CA_KEY_FILE, and \
             AH_EXECUTOR_TRUST_DOMAIN, or set none to keep enrollment disabled"
        ),
    }
}

/// How [`DefaultServerDependencies::build`] wires the instance.
struct BuildOptions {
    /// Whether the task executor runs. A read-only replay server must not pick
    /// up queued persisted sessions.
    start_executor: bool,
    /// Test-support seam into the executor's launches.
    #[cfg(feature = "test-support")]
    launch_probe: Option<Arc<dyn crate::launch_fence::LaunchProbe>>,
    /// Test-support seam into the session store's inserts.
    #[cfg(feature = "test-support")]
    insert_probe: Option<Arc<dyn crate::models::SessionInsertProbe>>,
    /// Where the host installs the backend the `cloud-vm-image` route launches
    /// through once it has one (the daemon, after its cloud launcher).
    cloud_vm_image_backend: crate::cloud_vm_image_launcher::CloudVmImageBackendSlot,
    /// The SQLite file of the machine's per-host daemon state, which the
    /// notification store (inbox tables and the agent-notification queue) keeps
    /// there while [`ServerConfig::single_owner_postgres`] moves the hub's shared
    /// state, the routing store included, to PostgreSQL
    /// (`specs/One-Click-Cloud-Launchers.md`, "Single-owner PostgreSQL mode").
    /// Required in that mode (the build refuses without it); ignored otherwise,
    /// where `database_path` is that file. It is a build option, not a
    /// [`ServerConfig`] field: `ServerConfig` is copied into every frame of a
    /// debug-build test's server start-up, and 24 more bytes of it tipped
    /// tests already at the 2 MiB stack limit into overflowing
    /// (`issues/2026-10-18-debug-build-tokio-worker-threads-run-server-tasks-near-their-2-mib-stack.org`).
    per_host_database_path: Option<String>,
    /// The `[supervision]` settings of the runners the task executor starts
    /// (Agent Session Supervision §3.3): the daemon resolves them from the
    /// host's own layers. A build option, not a [`ServerConfig`] field, for
    /// the stack-size reason given on `per_host_database_path`.
    runner_supervision: ah_session_supervision::runner_settings::RunnerSupervisionSettings,
    /// Whether the task executor starts its runners as transient systemd user
    /// services of their own where a user manager answers
    /// (`TaskExecutor::with_runner_units`): the per-user daemon's server only.
    runner_units: bool,
    /// The per-user daemon's stable task-manager socket, handed to the
    /// supervised runners its executor launches
    /// (`TaskExecutor::with_daemon_task_manager_socket`).
    daemon_task_manager_socket: Option<std::path::PathBuf>,
    /// The daemon's one ledger of runner heartbeats, shared with its recording
    /// aggregator (RA-M12); `None`: the executor keeps its own.
    runner_beats: Option<std::sync::Arc<ah_session_supervision::runner_beats::RunnerBeatLedger>>,
}

impl BuildOptions {
    fn serving() -> Self {
        Self {
            start_executor: true,
            #[cfg(feature = "test-support")]
            launch_probe: None,
            #[cfg(feature = "test-support")]
            insert_probe: None,
            cloud_vm_image_backend: Default::default(),
            per_host_database_path: None,
            runner_supervision: Default::default(),
            runner_units: false,
            daemon_task_manager_socket: None,
            runner_beats: None,
        }
    }

    fn read_only() -> Self {
        Self {
            start_executor: false,
            ..Self::serving()
        }
    }
}

/// The future of [`DefaultServerDependencies::build`], on the heap.
///
/// Awaited unboxed, `build`'s state machine would be embedded in its caller's
/// future and in its caller's caller's, and in an unoptimized build each of
/// their poll frames keeps stack slots for it as well. Server start-up is
/// already deep (see [`crate::server::ServerFuture`]), so every public
/// constructor returns this boxed future and its callers hold only a pointer.
type BuildFuture =
    std::pin::Pin<Box<dyn std::future::Future<Output = Result<DefaultServerDependencies>> + Send>>;

impl DefaultServerDependencies {
    /// Build default dependencies (SQLite + TaskExecutor) and start background workers
    pub fn new(config: ServerConfig) -> BuildFuture {
        Self::build_boxed(config, BuildOptions::serving())
    }

    /// [`Self::new`], with the task executor's `cloud-vm-image` route launching
    /// through the backend the caller later installs in `backend` (it fails
    /// closed until then).
    pub fn new_with_cloud_vm_image_backend(
        config: ServerConfig,
        backend: crate::cloud_vm_image_launcher::CloudVmImageBackendSlot,
    ) -> BuildFuture {
        let mut options = BuildOptions::serving();
        options.cloud_vm_image_backend = backend;
        Self::build_boxed(config, options)
    }

    /// [`Self::new_with_cloud_vm_image_backend`] for the single-owner PostgreSQL
    /// mode ([`ServerConfig::single_owner_postgres`]): the notification store's
    /// inbox tables and agent-notification queue live in the SQLite file
    /// `per_host_database_path` (the machine's per-host state) while its routes
    /// and inbox go to the hub's PostgreSQL. A server in that mode built through
    /// any other constructor refuses to build.
    pub fn new_single_owner_postgres(
        config: ServerConfig,
        backend: crate::cloud_vm_image_launcher::CloudVmImageBackendSlot,
        per_host_database_path: String,
    ) -> BuildFuture {
        let mut options = BuildOptions::serving();
        options.cloud_vm_image_backend = backend;
        options.per_host_database_path = Some(per_host_database_path);
        Self::build_boxed(config, options)
    }

    /// The per-user daemon's server: [`Self::new_with_cloud_vm_image_backend`],
    /// or [`Self::new_single_owner_postgres`] when `per_host_database_path`
    /// is given, whose task executor starts its runners with the
    /// `[supervision]` settings `runner_supervision` (Agent Session
    /// Supervision §3.3; the daemon reads them from the host's own layers),
    /// each as a transient systemd user service of its own where a user
    /// manager answers (`specs/Live-Upgrades.md` § Who starts the runner).
    pub fn new_daemon(
        config: ServerConfig,
        backend: crate::cloud_vm_image_launcher::CloudVmImageBackendSlot,
        per_host_database_path: Option<String>,
        runner_supervision: ah_session_supervision::runner_settings::RunnerSupervisionSettings,
        daemon_task_manager_socket: Option<std::path::PathBuf>,
        runner_beats: std::sync::Arc<ah_session_supervision::runner_beats::RunnerBeatLedger>,
    ) -> BuildFuture {
        let mut options = BuildOptions::serving();
        options.daemon_task_manager_socket = daemon_task_manager_socket;
        options.runner_beats = Some(runner_beats);
        options.cloud_vm_image_backend = backend;
        options.per_host_database_path = per_host_database_path;
        options.runner_supervision = runner_supervision;
        // The daemon's runners are units of their own, which outlive it
        // (`specs/Live-Upgrades.md` § Who starts the runner).
        options.runner_units = true;
        Self::build_boxed(config, options)
    }

    /// [`Self::new`], with a [`crate::launch_fence::LaunchProbe`] installed on
    /// the task executor (tests that stop or cancel a session at a chosen
    /// point of its launch only).
    #[cfg(feature = "test-support")]
    #[doc(hidden)]
    pub fn new_with_launch_probe(
        config: ServerConfig,
        probe: Arc<dyn crate::launch_fence::LaunchProbe>,
    ) -> BuildFuture {
        let mut options = BuildOptions::serving();
        options.launch_probe = Some(probe);
        Self::build_boxed(config, options)
    }

    /// [`Self::new_read_only`], with a [`crate::models::SessionInsertProbe`]
    /// installed on the session store (tests of a session insert that fails
    /// between its row and its commit only).
    #[cfg(feature = "test-support")]
    #[doc(hidden)]
    pub fn new_read_only_with_insert_probe(
        config: ServerConfig,
        probe: Arc<dyn crate::models::SessionInsertProbe>,
    ) -> BuildFuture {
        let mut options = BuildOptions::read_only();
        options.insert_probe = Some(probe);
        Self::build_boxed(config, options)
    }

    /// [`Self::new_read_only`] in the single-owner PostgreSQL mode
    /// ([`ServerConfig::single_owner_postgres`]), with `per_host_database_path`
    /// as the machine's per-host SQLite file (see
    /// [`Self::new_single_owner_postgres`]). For tests that run several servers
    /// over one PostgreSQL database and drive their sessions themselves, so no
    /// task executor may pick the sessions up.
    #[cfg(feature = "test-support")]
    #[doc(hidden)]
    pub fn new_read_only_single_owner_postgres(
        config: ServerConfig,
        per_host_database_path: String,
    ) -> BuildFuture {
        let mut options = BuildOptions::read_only();
        options.per_host_database_path = Some(per_host_database_path);
        Self::build_boxed(config, options)
    }

    /// Build dependencies for read-only replay/inspection.
    ///
    /// This wires the same database and session-store stack as `new()`, but does
    /// not start the task executor. Historical replay servers must not pick up
    /// queued persisted sessions and execute them as fresh work. Nor does it
    /// start background workers: it catches the recordings index up inline
    /// before returning, and runs no wait-state backfill and no delivery
    /// projection recovery.
    pub fn new_read_only(config: ServerConfig) -> BuildFuture {
        Self::build_boxed(config, BuildOptions::read_only())
    }

    /// [`Self::build`] behind a pointer ([`BuildFuture`]).
    fn build_boxed(config: ServerConfig, options: BuildOptions) -> BuildFuture {
        Box::pin(Self::build(config, options))
    }

    async fn build(config: ServerConfig, options: BuildOptions) -> Result<Self> {
        let start_executor = options.start_executor;
        // SDS5: the session listener this server's sessions are told. An
        // embedder that serves one itself names it in the configuration
        // (`ah daemon`, `ah acp`); any other server whose executor launches
        // sessions binds its own here, before the executor starts (it may
        // relaunch a persisted session at once), so every session it launches
        // is told the address `Server::bind` then serves. A server that
        // launches none binds none.
        let session_listener = match config.session_listener_addr {
            None if start_executor => crate::data_auth::SessionListenerSlot::bind_own()
                .context("binding the server's session listener")?,
            named => crate::data_auth::SessionListenerSlot::named(named),
        };
        // The capability registry: the step capabilities and the connector
        // capabilities, with the tiers the served connectors give them
        // (Department-SaaS-Connectors.md § "The connector entries of the
        // registry"). A failure stops the server rather than leaving it with
        // the step capabilities alone.
        let capability_registry =
            crate::handlers::connector_catalog::load_capability_registry().await?;
        // Notification-Routing A.1 wires its own SqlitePool against the
        // same database URL (sqlite only — postgres support lands later).
        // Captured here so we can build the store after the main DB.
        let nr_sqlite_url: Option<String> =
            notification_store_sqlite_url(&config, options.per_host_database_path.as_deref())?;

        let real_hosted = matches!(
            config.deployment_mode,
            crate::config::DeploymentMode::MultiTenant
        ) && config.platform.enabled
            && !config.platform.local_identity_fixtures_enabled;
        let db = if real_hosted {
            let serving_url = config.platform.serving_database_url.as_deref().ok_or_else(|| {
                anyhow::anyhow!(
                    "real-hosted dependency construction requires AH_SERVING_DATABASE_URL"
                )
            })?;
            // The real-hosted state database is an already-prepared schema
            // connection under the restricted request identity. This path is
            // deliberately incapable of running product migrations.
            let signer = config.platform.org_context_signer.clone().ok_or_else(|| {
                anyhow::anyhow!(
                    "real-hosted dependency construction requires an explicit org-context signer"
                )
            })?;
            let security_schema = config
                .hosted_pg_names
                .as_ref()
                .map(|names| names.sec_schema.as_str())
                .unwrap_or("ah_security");
            let signer = signer.with_security_schema(security_schema).map_err(|error| {
                anyhow::anyhow!("invalid hosted security schema for org-context signer: {error}")
            })?;
            Arc::new(
                Database::connect_existing_postgres(serving_url, &Default::default())
                    .await?
                    .with_tenant_transaction_context(Arc::new(PlatformTenantTransactionContext {
                        signer,
                    })),
            )
        } else if config.single_owner_postgres {
            // The explicitly selected single-owner PostgreSQL mode (the OSS hub
            // with `database.backend = "postgresql"`): the hub's own state in
            // one PostgreSQL database, one owner principal, no org context and
            // no row-level security. It migrates the schema like the SQLite
            // open does, and refuses a database carrying the hosted security
            // layer. The selection is `ServerConfig::single_owner_postgres`,
            // set only by `with_single_owner_postgres`; this branch is never
            // reached from a PostgreSQL URL alone.
            anyhow::ensure!(
                crate::config::is_postgres(&config.database_path),
                "single-owner PostgreSQL mode is selected but the database is not a PostgreSQL URL"
            );
            Arc::new(
                Database::open_single_owner_postgres(&config.database_path, &Default::default())
                    .await
                    .with_context(|| {
                        format!(
                            "opening the hub's single-owner PostgreSQL database {}",
                            crate::config::redact_url_credentials(&config.database_path)
                        )
                    })?,
            )
        } else if config.database_path == ":memory:" {
            Arc::new(Database::open_in_memory().await?)
        } else if crate::config::is_postgres(&config.database_path)
            && config.platform.org_context_signer.is_some()
        {
            // A PostgreSQL deployment that is NOT the hosted plane still needs
            // an org-context authority, and until this branch existed it had no
            // way to be given one.
            //
            // `Database::begin_tenant_tx` fails closed on PostgreSQL whenever no
            // `TenantTransactionContext` is attached
            // (`ah_local_db::connection::Database::begin_tenant_tx`: *"PostgreSQL
            // always requires an explicit provider and fails closed when it is
            // absent"*), and every tenant-store operation goes through it — the
            // task path reaches it through `resolve_database_configuration`
            // before it has written anything. The hosted branch above was the
            // only code that ever attached a provider, so a server configured
            // with a PostgreSQL `database_path` outside the hosted plane
            // answered every such operation with that refusal and could serve
            // nothing at all.
            //
            // The authority is the SAME typed
            // `ah_platform_api::security::OrgContextSigner` the hosted branch
            // uses, through the same `PlatformTenantTransactionContext` adapter,
            // and it arrives only through typed configuration (the deployment's
            // `AH_ORG_CONTEXT_HMAC_KEY`; `crate::config::PlatformConfig`). There
            // is no environment or process-global rediscovery here, and a
            // deployment that configures NO signer keeps the fail-closed refusal
            // exactly as before — this branch widens nothing for such a
            // deployment, because its condition does not hold.
            //
            // Like the hosted branch, it connects to an ALREADY-PREPARED schema
            // rather than migrating. That is forced rather than chosen: a
            // database carrying the signed-org-context security layer was
            // prepared by the designated migrator (`ah_migrate::run_migration`
            // with `platform_names`), and `Database::open` would drop and
            // recreate it, destroying that layer along with the roles the
            // serving login authenticates as.
            //
            // The signer is re-bound to `hosted_pg_names`' security schema when
            // the deployment names one, for the same reason the hosted branch
            // does it: the schema lives in the signer, and a signer decoded from
            // the environment carries the production default.
            let signer = config
                .platform
                .org_context_signer
                .clone()
                .expect("the branch condition established that a signer is configured");
            let signer = match config.hosted_pg_names.as_ref() {
                Some(names) => signer.with_security_schema(&names.sec_schema).map_err(|error| {
                    anyhow::anyhow!("invalid security schema for the org-context signer: {error}")
                })?,
                None => signer,
            };
            Arc::new(
                Database::connect_existing_postgres(&config.database_path, &Default::default())
                    .await?
                    .with_tenant_transaction_context(Arc::new(PlatformTenantTransactionContext {
                        signer,
                    })),
            )
        } else {
            // Ensure the database path has a proper URL scheme prefix.
            // If a raw path is provided (e.g., "/path/to/db.sqlite"), we add "sqlite:".
            // If it already has a scheme (e.g., "sqlite:" or "postgres:"), use as-is.
            let db_url = if config.database_path.starts_with("sqlite:")
                || config.database_path.starts_with("postgres:")
                || config.database_path.starts_with("postgresql:")
            {
                config.database_path.clone()
            } else {
                format!("sqlite:{}", config.database_path)
            };
            // HHP-M1: opening the database, its migrations included, is timed
            // as the `migration` job (logged when over 1 s).
            Arc::new(
                ah_hub_metrics::time_job(
                    ah_hub_metrics::Job::Migration,
                    Database::open(&db_url, &Default::default()),
                )
                .await?,
            )
        };
        // The WAL is checkpointed off the request path (HHP-M5, audit row
        // X3); `wal_autocheckpoint` only bounds it should this fall behind.
        // Nothing on PostgreSQL or in-memory SQLite.
        let _wal_checkpointer = db.spawn_wal_checkpointer(HUB_WAL_CHECKPOINT_INTERVAL);
        // The one-time fill of the capability policies' `admitted` lists
        // (Department-SaaS-Connectors.md § "Capability sets", "Entries
        // written before `admitted` existed"), before any write is served.
        // A failure does not stop the server: an entry left unfilled only
        // makes its members stricter, and the next start tries again.
        match crate::handlers::capability_policy::upgrade_admitted_at_start(
            db.as_ref(),
            &capability_registry.current(),
        )
        .await
        {
            Ok(report) if report.failed > 0 => tracing::warn!(
                filled = report.filled,
                failed = report.failed,
                "some capability policies written before `admitted` existed could not be \
                 filled; a later start tries them again"
            ),
            Ok(report) if report.filled > 0 => tracing::info!(
                policies = report.filled,
                "capability policies written before `admitted` existed were filled"
            ),
            Ok(_) => {}
            Err(error) => tracing::warn!(
                error = %error,
                "the capability policies written before `admitted` existed could not be filled; \
                 their set entries only tighten until a later start fills them"
            ),
        }
        // HHP-M5: the appends' group commits, totals since start, read at
        // each scrape: how many appends a commit carries, and where its time
        // goes (the write lock against the fsync). Weak: the collector never
        // keeps a closed database alive.
        {
            let db = Arc::downgrade(&db);
            ah_hub_metrics::register_collector("group_commit", move || {
                if let Some(db) = db.upgrade() {
                    let totals = db.hwm_commit_breakdown();
                    ah_hub_metrics::set_group_commit_totals(
                        totals.commits,
                        totals.bumps,
                        totals.acquire,
                        totals.statements,
                        totals.commit,
                    );
                }
            });
        }
        if real_hosted {
            let names = config
                .hosted_pg_names
                .clone()
                .unwrap_or_else(ah_platform_api::schema::PgNames::production);
            let delivery_worker_role =
                ah_local_db::hosted_session_delivery_worker_role(&names.worker)
                    .context("derive hosted durable-delivery worker role")?;
            validate_real_hosted_delivery_worker_role(
                db.pool(),
                &names.worker,
                &delivery_worker_role,
            )
            .await?;
            validate_real_hosted_session_delivery_posture(db.pool(), &names, &delivery_worker_role)
                .await?;
            validate_real_hosted_task_operations_posture(db.pool(), &names, &delivery_worker_role)
                .await?;
            validate_real_hosted_workspace_feed_events_posture(
                db.pool(),
                &names,
                &delivery_worker_role,
            )
            .await?;
            validate_real_hosted_workspace_feed_sweep_posture(
                db.pool(),
                &names,
                &delivery_worker_role,
            )
            .await?;
            validate_real_hosted_task_wait_events_posture(db.pool(), &names, &delivery_worker_role)
                .await?;
            validate_real_hosted_workflow_runs_posture(db.pool(), &names, &delivery_worker_role)
                .await?;
            validate_real_hosted_workflow_node_instances_posture(
                db.pool(),
                &names,
                &delivery_worker_role,
            )
            .await?;
        }
        let background_db = if real_hosted {
            let worker_url = config.platform.worker_database_url.as_deref().ok_or_else(|| {
                anyhow::anyhow!(
                    "real-hosted dependency construction requires AH_WORKER_DATABASE_URL"
                )
            })?;
            let worker = Arc::new(
                Database::connect_existing_postgres(worker_url, &Default::default()).await?,
            );
            let names = config
                .hosted_pg_names
                .clone()
                .unwrap_or_else(ah_platform_api::schema::PgNames::production);
            let delivery_worker_role =
                ah_local_db::hosted_session_delivery_worker_role(&names.worker)
                    .context("derive hosted durable-delivery worker role")?;
            let mut delivery_names = names.clone();
            delivery_names.worker = delivery_worker_role.clone();
            let principal = ah_platform_api::security::assert_connected_principal_safe_in(
                worker.pool(),
                &delivery_names,
                &delivery_worker_role,
            )
            .await
            .context("inspect real-hosted worker database principal")?;
            if !principal.is_safe() {
                anyhow::bail!(
                    "real-hosted worker database principal is unsafe; refusing background startup: {}",
                    principal.describe()
                );
            }
            validate_real_hosted_ported_background_worker(worker.pool(), &names.worker).await?;
            worker
        } else {
            Arc::clone(&db)
        };
        // The badge relations are class B (`specs/Hosted-Tenant-Isolation.md`):
        // on the real-hosted plane the request login holds nothing on them,
        // and the badge stores run on the badge service's own pool, whose
        // connections assume the badge role as they open. The role's posture
        // was verified above (`validate_real_hosted_badge_service_role`).
        let badge_service_pool = if real_hosted {
            let names = config
                .hosted_pg_names
                .clone()
                .unwrap_or_else(ah_platform_api::schema::PgNames::production);
            let badge_role = ah_local_db::hosted_badge_service_role(&names.request)
                .context("derive hosted badge service role")?;
            Some(
                ah_local_db::connect_badge_service_pool(
                    &config.database_path,
                    &badge_role,
                    BADGE_SERVICE_POOL_CONNECTIONS,
                )
                .await
                .context("open the hosted badge service pool")?,
            )
        } else {
            None
        };
        let mut background_abort_handles = Vec::new();
        if let Some(recordings_dir) = config.recordings_dir.clone() {
            if start_executor {
                let handle =
                    spawn_recordings_index_backfill(Arc::clone(&background_db), recordings_dir);
                background_abort_handles.push(handle.abort_handle());
            } else {
                ah_hub_metrics::in_background(
                    ah_hub_metrics::Job::StartupBackfill,
                    backfill_recordings_index_from_events_ahr(&background_db, &recordings_dir),
                )
                .await?;
            }
        }

        // Notification-Routing A.1: open a dedicated SqlitePool against
        // the same DB path and run the embedded migrations.  Failures
        // here are logged but do NOT block server boot — the notification
        // routes endpoints will surface 503 until the store is wired.
        let notification_routes: Option<Arc<ah_notification_routing::NotificationStore>> =
            match nr_sqlite_url {
                None => None,
                Some(url) => {
                    // Boxed and out of line: this function's frame is already near
                    // the 2 MiB test-thread stack in debug builds, and the inline
                    // PostgreSQL attach made `tenant_isolation`,
                    // `feedback_channel_symmetry` and others overflow it
                    // (issues/2026-10-18-debug-build-tokio-worker-threads-run-server-tasks-near-their-2-mib-stack.org).
                    let opened = Box::pin(open_notification_routing_store(
                        &url,
                        config.single_owner_postgres,
                        &config.database_path,
                    ))
                    .await?;
                    match opened {
                        Ok(store) => Some(Arc::new(store)),
                        Err(err) => {
                            tracing::warn!(
                                error = %err,
                                "failed to open notification-routing store; \
                                 /api/v1/notification-routes will return 503",
                            );
                            None
                        }
                    }
                }
            };

        // Notification-Routing A.2: build the sink registry.  When the
        // store is wired, register the WebUI inbox sink (the only sink
        // that ships at A.2).  When the store is None, leave the
        // registry empty — tests may still inject mock sinks via
        // `AppState::notification_sinks.register(...)` after `into_state`.
        //
        // A.4 also registers the ChatSessionSink against a stub
        // `ProductionChatSessionDispatch` so routes referencing
        // `SinkKind::ChatSession` parse correctly even before the
        // rest-server grows an "active manager-agent session for user"
        // resolver.  Until that resolver lands the sink reports every
        // delivery as `Unavailable`, and the router falls through to
        // the next sink in the chain (typically `WebUiInbox`).  See
        // `ah_notification_routing::ProductionChatSessionDispatch` for
        // the honesty note.
        let notification_sinks = ah_notification_routing::SinkRegistry::new();
        if let Some(store) = &notification_routes {
            let sink =
                std::sync::Arc::new(ah_notification_routing::WebUiInboxSink::new(store.clone()));
            notification_sinks.register(sink as std::sync::Arc<dyn ah_notification_routing::Sink>);
            // A.4: register the chat_session sink against the stub
            // production dispatch.  Tests that exercise the sink
            // overwrite this registration with a `ChatSessionSink`
            // backed by a `TestChatSessionDispatch`.
            let dispatch: std::sync::Arc<dyn ah_notification_routing::ChatSessionDispatch> =
                std::sync::Arc::new(ah_notification_routing::ProductionChatSessionDispatch::new());
            let chat_sink =
                std::sync::Arc::new(ah_notification_routing::ChatSessionSink::new(dispatch));
            notification_sinks
                .register(chat_sink as std::sync::Arc<dyn ah_notification_routing::Sink>);
            // A.5: register the email sink against the stub production
            // dispatch.  The stub reports every send as `Unavailable`
            // ("no email install configured") so the router falls
            // through to the next sink in the chain (typically
            // `WebUiInbox`).  Tests overwrite this registration with
            // an `EmailSink` backed by a `TestEmailDispatch`.  A real
            // production dispatch (talking to `ChatOrgInstallStore` +
            // `EmailApiClient`) is the natural follow-up; see
            // `ah_notification_routing::ProductionEmailDispatch` for
            // the honesty note.
            let email_dispatch: std::sync::Arc<dyn ah_notification_routing::EmailSendDispatch> =
                std::sync::Arc::new(ah_notification_routing::ProductionEmailDispatch::new());
            let email_sink =
                std::sync::Arc::new(ah_notification_routing::EmailSink::new(email_dispatch));
            notification_sinks
                .register(email_sink as std::sync::Arc<dyn ah_notification_routing::Sink>);
            // A.7: register the webhook sink unconditionally — it has
            // no external state at the sink-instance level (per-route
            // URL + secret + retry policy come from the matched
            // route's `sink_config`).  Tests may override this
            // registration with one that points at a wiremock
            // instance, but in practice they just publish through the
            // default sink with a `sink_config.url` pointing at
            // wiremock.
            let webhook_sink = std::sync::Arc::new(ah_notification_routing::WebhookSink::new());
            notification_sinks
                .register(webhook_sink as std::sync::Arc<dyn ah_notification_routing::Sink>);
            // A.7: register the SMS sink when Twilio credentials are
            // configured via the environment (TWILIO_ACCOUNT_SID +
            // TWILIO_AUTH_TOKEN + TWILIO_FROM_NUMBER).  When any of
            // them is missing, we skip registration — the router will
            // surface a "no sink for kind=sms" warning if a route
            // references the kind, which is the right behavior for an
            // unconfigured deployment.  Tests overwrite this
            // registration with an `SmsSink` backed by a
            // `TestSmsProvider`.
            if let Some(twilio) = ah_notification_routing::TwilioProvider::from_env() {
                let provider: std::sync::Arc<dyn ah_notification_routing::SmsProvider> =
                    std::sync::Arc::new(twilio);
                let sms_sink = std::sync::Arc::new(ah_notification_routing::SmsSink::new(provider));
                notification_sinks
                    .register(sms_sink as std::sync::Arc<dyn ah_notification_routing::Sink>);
            }
        }

        // Notification-Routing A.10c: the Web Push provider and the `push`
        // sink, when a VAPID key is configured. The private key is a server
        // credential (`specs/Notification-Routing.md` § Database Schema: never
        // a table column), read through `server_secrets` like the Twilio
        // credentials; the subject is the hub's origin or a `mailto:` contact
        // (RFC 8292 § 2.1), which push services require. Without both, push
        // stays off: the key endpoint answers 503 and a route to `push`
        // falls through.
        let notification_webpush = webpush_provider_from_env();
        if let (Some(store), Some(provider)) = (&notification_routes, &notification_webpush) {
            let providers: Vec<std::sync::Arc<dyn ah_notification_routing::PushProvider>> =
                vec![provider.clone() as std::sync::Arc<dyn ah_notification_routing::PushProvider>];
            let push_sink = std::sync::Arc::new(ah_notification_routing::PushSink::new(
                store.clone(),
                providers,
            ));
            notification_sinks
                .register(push_sink as std::sync::Arc<dyn ah_notification_routing::Sink>);
        }

        // Notification-Routing A.3: build the route resolver alongside
        // the store + sink registry so the publish path consults the
        // full DelegatedAgent → User → Tenant → BuiltInDefault
        // precedence chain.  The resolver holds the shipped built-in
        // routes in-memory (see `ah_notification_routing::builtin`); no
        // DB writes are required at boot.
        // Notification-Routing A.10a/A.10b: the live client attention state the
        // PresenceTracker reads (fed by `PUT /api/v1/ui/clients/{id}`).
        let notification_screens = ah_notification_routing::InMemoryScreens::new();
        // A.10d: the live clients' notification streams, and the `screen`
        // sink that rings the client the user is at.
        let notification_screen_hub = ah_notification_routing::ScreenHub::new();
        let notification_resolver: Option<Arc<ah_notification_routing::RouteResolver>> =
            notification_routes.as_ref().map(|store| {
                // A.10a: `presence_state` route filters read the live attention state.
                Arc::new(
                    ah_notification_routing::RouteResolver::new(store.clone())
                        .with_screens(notification_screens.clone()),
                )
            });

        // Notification-Routing A.6: shared awaiters registry threaded
        // through every per-request router.  Always present so
        // in-process source code can register awaiters even when the
        // store is `None`.
        let notification_awaiters = Arc::new(ah_notification_routing::PendingAwaitRegistry::new());

        // The TTL reaper is spawned once the state exists (below): it tells
        // the responsibility feed of each digest it expires.
        if let Some(store) = notification_routes.as_ref() {
            // RA-M7a: queue writes the daemon did not make wake their
            // sessions' waiting monitors. Runs for the process's lifetime.
            let _watch =
                crate::session_queue::spawn_foreign_queue_write_watch(store.pool().clone());
        }

        // Create AHR event writer registry if recordings directory is configured
        // The hub keeps a writer open per active session: its cap follows
        // its open-file limit rather than the daemon's 64 (HHP-M5, I5).
        let ahr_event_writers = config.recordings_dir.as_ref().map(|recordings_dir| {
            Arc::new(
                AhrEventWriterRegistry::new(recordings_dir.clone(), config.event_storage_policy)
                    .with_max_cached_writers(crate::ahr_events::writer_cap_for_this_process()),
            )
        });

        let session_store = match (real_hosted, ahr_event_writers.as_ref()) {
            (true, Some(writers)) => {
                DatabaseSessionStore::with_ahr_writers_request(Arc::clone(&db), Arc::clone(writers))
            }
            (true, None) => DatabaseSessionStore::new_request(Arc::clone(&db)),
            (false, Some(writers)) => {
                DatabaseSessionStore::with_ahr_writers(Arc::clone(&db), Arc::clone(writers))
            }
            (false, None) => DatabaseSessionStore::new(Arc::clone(&db)),
        };
        // A hosted deployment never runs Git in a session's workspace on this
        // server: the path is the tenant's, on its executor. The background
        // store below shares this setting.
        let session_store = session_store
            .with_server_workspace_inspection(crate::hosted_placement::local_execution_allowed(
                &config,
            ))
            .with_badge_deployment_mode(config.deployment_mode)
            .with_owner_node(config.replica.as_ref().and_then(|r| r.session_owner()));
        // The persisted per-session wait state (`crate::wait_state`) is kept
        // by a single-user server only: a multi-tenant server's logins hold
        // no authority on `session_wait_state` yet
        // (`REAL_HOSTED_UNSERVED_TENANT_TABLES`). The background store below
        // shares this setting.
        let session_store = session_store.with_wait_state(crate::wait_state::kept_on(&config));
        // So is the durable record of deleted sessions (`session_deletions`,
        // also an unserved tenant table): read back here, so a session this
        // server deleted stays deleted across restarts.
        let session_store = if crate::wait_state::kept_on(&config) {
            let recorded = ah_local_db::recorded_session_deletions(db.pool())
                .await
                .context("reading the record of deleted sessions")?;
            session_store.with_recorded_deletions(recorded)
        } else {
            session_store
        };
        // Each session's configured LLM credential, at rest in the vault of
        // the daemon's credential registry (`crate::session_credentials`).
        let session_credentials = config.session_credentials.clone().or_else(|| {
            let dir = config.credential_registry.as_ref()?.storage_dir().ok()?;
            Some(Arc::new(
                crate::session_credentials::VaultSessionCredentials::from_environment(dir),
            )
                as crate::session_credentials::SharedSessionCredentials)
        });
        let session_store = session_store.with_session_credentials(session_credentials);
        #[cfg(feature = "test-support")]
        let session_store = match options.insert_probe.clone() {
            Some(probe) => session_store.with_insert_probe(probe),
            None => session_store,
        };
        // Agent Notification Channel M7, class 3: a finalized feedback answer
        // or Manager correction becomes a pointer on the recipient's
        // notification queue. The queue lives in the notification store's
        // database — the one the recipient's `ah agent notifications` reads — so the
        // publisher is built over that store, and only when there is one.
        let session_store = Arc::new(match notification_routes.as_ref() {
            Some(store) => session_store.with_inbound_message_publisher(
                ah_notification_routing::inbound_message_publisher(store),
            ),
            None => session_store,
        });
        // Session LLM credentials that ended while the server was down, or
        // were ended by another process, are forgotten now: a session that is
        // gone or whose obligation is terminal, and the cases the
        // specification leaves open (`crate::session_credentials`); an open
        // obligation's is kept. While the server runs, the terminal commit
        // and the lifecycle journal forget each as it ends.
        {
            let sweeping = Arc::clone(&session_store);
            tokio::spawn(async move {
                let removed = sweeping.sweep_session_credentials().await;
                if removed > 0 {
                    tracing::info!(
                        removed,
                        "forgot the LLM credentials of sessions that had ended"
                    );
                }
            });
        }

        // Both the maintenance builder and the executor's launch-time Layer-4
        // service can spawn `ah vm starting-point`. Never propagate the
        // request credential to those background child processes.
        let background_database_path = background_database_path(&config, real_hosted)?;

        let branch_maintenance_service =
            crate::state::default_branch_maintenance_service_with_database_path(
                Arc::clone(&background_db),
                background_database_path,
            );

        let background_session_store = if real_hosted {
            Arc::new(session_store.with_shared_runtime_state_background(Arc::clone(&background_db)))
        } else {
            Arc::clone(&session_store)
        };

        // Recover the DB -> AHR/cache projection checkpoint before accepting
        // new delivery work. Transport is never repeated: only operations that
        // already committed `delivered` are replayed here.
        let recovery_store: Arc<dyn SessionStore> = background_session_store.clone();
        let recovered_delivery_projections =
            crate::session_delivery::recover_unprojected_delivery_history(&recovery_store)
                .await
                .context("recover durable session delivery projections")?;
        if recovered_delivery_projections > 0 {
            tracing::info!(
                recovered_delivery_projections,
                "Recovered durable session delivery projections"
            );
        }
        if start_executor {
            // A projection can fail after the SQL finalization commit while the
            // server keeps running (for example, a temporarily unavailable
            // recordings path). Startup replay alone would leave AHR-only
            // deployments without visible history until the next restart.
            // Retry only DB-terminal `delivered` rows; this worker never calls
            // transport and the SQL cursor makes every projection idempotent.
            let projection_store = Arc::clone(&recovery_store);
            let projection_recovery = tokio::spawn(async move {
                let mut interval = tokio::time::interval(std::time::Duration::from_secs(5));
                interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                interval.tick().await;
                loop {
                    interval.tick().await;
                    match crate::session_delivery::recover_unprojected_delivery_history(
                        &projection_store,
                    )
                    .await
                    {
                        Ok(0) => {}
                        Ok(recovered) => tracing::info!(
                            recovered_delivery_projections = recovered,
                            "Recovered durable session delivery projections after startup"
                        ),
                        Err(error) => tracing::warn!(
                            error = %error,
                            "Durable session delivery projection recovery will retry"
                        ),
                    }
                }
            });
            background_abort_handles.push(projection_recovery.abort_handle());
        }

        // HHP-M4 F5: topics of ended sessions are evicted a while after they
        // end (`ActiveSessionConfig::linger_after_end`). A serving hub only:
        // read-only dependencies start no tasks (their callers drop the
        // handles), and a short-lived reader's topics end with it.
        if let Some(topics) = session_store.active_sessions().filter(|_| start_executor) {
            let eviction = topics.spawn_eviction(crate::active_session::EVICTION_INTERVAL);
            background_abort_handles.push(eviction.abort_handle());
        }

        let session_store_trait: Arc<dyn SessionStore> = session_store.clone();

        // For now, use the baked-in default catalog; once remote discovery is wired,
        // this can be constructed from configuration.
        let agent_catalog = Arc::new(ah_core::agent_catalog::RemoteAgentCatalog::default_catalog());
        let agentharborfs_snapshots = Arc::new(AgentHarborFsSnapshotService::for_config(&config)?);

        // Build the bot-manager primitives (master KEK, per-tenant DEK
        // manager, and the DB-backed channel store).
        let token_cipher = Arc::new(load_or_generate_token_cipher(&config)?);
        let data_key_manager = if real_hosted {
            Arc::new(TenantDataKeyManager::for_database(
                Arc::clone(&db),
                Arc::clone(&token_cipher),
            ))
        } else {
            Arc::new(TenantDataKeyManager::new(
                Arc::clone(&db),
                Arc::clone(&token_cipher),
            ))
        };
        let channel_store: Arc<dyn ChannelStore> = if real_hosted {
            Arc::new(DbChannelStore::for_database(
                Arc::clone(&db),
                Arc::clone(&data_key_manager),
            ))
        } else {
            Arc::new(DbChannelStore::new(
                Arc::clone(&db),
                Arc::clone(&data_key_manager),
            ))
        };
        let background_channel_store: Arc<dyn ChannelStore> = if real_hosted {
            let background_data_key_manager =
                Arc::new(TenantDataKeyManager::for_background_database(
                    Arc::clone(&background_db),
                    Arc::clone(&token_cipher),
                ));
            Arc::new(DbChannelStore::for_background_database(
                Arc::clone(&background_db),
                background_data_key_manager,
            ))
        } else {
            Arc::clone(&channel_store)
        };
        // The deployment's SDK signing key when one is configured (a hosted
        // deployment cannot boot without it), so every replica verifies the
        // tokens every other replica mints, across restarts too. Created before
        // the executor, which mints session capability tokens with it (SDS5).
        let sdk_tokens = Arc::new(crate::sdk_auth::SdkTokenIssuer::for_deployment(
            config.platform.sdk_token_key.as_ref(),
        ));
        // One set of side-effect counters for the instance: the request
        // handlers (task creation, subscriptions) and the executor (clones,
        // process starts, credential release) both count into it.
        let side_effects: Arc<crate::side_effects::SideEffectCounters> = Arc::default();
        // SDS10: the brokers of granted endpoint sources, and the Approval Bus
        // registries their dynamic operations park on (answered through the
        // human-UI routes of `DataAccess`).
        let endpoint_approvals = crate::endpoint_brokers::EndpointApprovalBridge::new();
        let endpoint_credentials = config.endpoint_credentials.clone().or_else(|| {
            let registry = config.credential_registry.as_ref()?;
            let dir = registry.storage_dir().ok()?;
            Some(
                Arc::new(crate::endpoint_brokers::VaultEndpointCredentials::from_environment(dir))
                    as crate::endpoint_brokers::SharedEndpointCredentials,
            )
        });
        let endpoint_brokers = Arc::new(
            crate::endpoint_brokers::EndpointBrokers::new(
                Arc::clone(&sdk_tokens),
                Arc::clone(&background_session_store) as Arc<dyn SessionStore>,
                Arc::clone(&background_db),
                config.data_access_policy.clone(),
                endpoint_credentials.clone(),
                endpoint_approvals.clone(),
            )
            .with_approval_timeout(config.endpoint_approval_timeout),
        );
        let (task_controller, executor_abort_handle): (
            Option<Arc<dyn TaskController>>,
            Option<tokio::task::AbortHandle>,
        ) = if start_executor {
            // The feedback relay delivers through the same tenant-scoped
            // channel store a request handler uses, on the worker database
            // the executor runs on; this is why the executor is built after
            // the channel stores.
            let feedback_relay = crate::feedback_relay::HandoffFeedbackRelay::new(
                crate::feedback_channels::FeedbackDeliveryContext::new(
                    Arc::clone(&background_db),
                    Arc::clone(&background_channel_store),
                    &config,
                    None,
                ),
            );
            let task_executor = build_default_task_executor(
                Arc::clone(&background_db),
                Arc::clone(&background_session_store),
                &config,
                background_database_path,
                Arc::clone(&branch_maintenance_service),
                options.cloud_vm_image_backend.clone(),
            )
            .with_runner_supervision(options.runner_supervision.clone())
            .with_runner_units(options.runner_units)
            .with_daemon_task_manager_socket(options.daemon_task_manager_socket.clone())
            .with_runner_beats_if(options.runner_beats.clone())
            // Admission reads (the session's contract, and the grants it is
            // re-authorized against at dispatch) run in the session's org's
            // signed REQUEST transaction: on a real hosted cell
            // `background_db` is the worker login, which holds no grant on
            // `execution_contracts`, `workspaces` or `team_members`.
            .with_admission_database(Arc::clone(&db))
            // SDS5: every locally launched session gets its capability token.
            // SDS7: its token lists the contract's `data-sources` grant, limited
            // to the sources the configuration offers to agents.
            .with_session_capabilities(
                crate::data_auth::SessionCapabilities::for_listener(
                    Arc::clone(&sdk_tokens),
                    session_listener.clone(),
                )
                .with_data_access_policy(config.data_access_policy.clone())
                .with_endpoint_brokers(Arc::clone(&endpoint_brokers))
                // FM23 (B38): a Manager session also gets a Bearer JWT of its
                // installer and the server's URL, minted here (the executor
                // holds no `jwt_secret`), living as long as the session's
                // capability token (FM23 step 5, Q4: a local launch keeps the
                // session token's lifetime; a placed session's credential
                // expires at its placement deadline).
                .with_manager_credentials(
                    crate::manager_consent::ManagerCredentials::for_session_tokens(
                        &config,
                        &sdk_tokens,
                    ),
                ),
            )
            .with_handoff_feedback_relay(feedback_relay)
            .with_side_effects(Arc::clone(&side_effects))
            // M8 E2b: every locally launched session's launcher is handed a
            // single-use token to register its connector record with this
            // server, at the URL a session on this host reaches it by
            // (platform TPWI connector hosts rule 5, decision 21). A
            // multi-tenant server keeps no records (the route answers 404),
            // so it mints none.
            .with_session_registration_url(
                (config.deployment_mode != crate::config::DeploymentMode::MultiTenant)
                    .then(|| crate::sdk_auth::sdk_base_url_for_config(&config))
                    .flatten(),
            );
            // Task completion criteria (TCC-AREQ7): a verdict of not met
            // reaches the agent on its own notification queue, which lives in
            // the notification store's database, the one its `ah agent
            // monitor` reads.
            let task_executor = match notification_routes.as_ref() {
                Some(store) => task_executor.with_notification_store(store.as_ref().clone()),
                None => task_executor,
            };
            // WA3: sessions whose contract pins a dependency closure are
            // prepared through the confined project-materializer preparer.
            let task_executor =
                match crate::contract_preparation::ContractWorkspacePreparer::from_config(
                    &config,
                    Arc::clone(&side_effects),
                ) {
                    Some(preparer) => task_executor.with_contract_preparer(preparer),
                    None => task_executor,
                };
            // NSP5: sessions admitted from a named starting point are
            // prepared from its publication.
            let task_executor =
                match crate::named_starting_point_sessions::NamedSessions::from_config(&config) {
                    Ok(sessions) => task_executor.with_named_sessions(sessions),
                    Err(_) => task_executor,
                };
            // Graph-Workflows GW4: a registered command's execution reaches
            // the SDK with a token bound to its own operation, at this
            // server's own address — so a run it starts is nested under the
            // run whose node it executes. A server bound to an ephemeral port
            // has no address to give it, and its executions get none.
            let task_executor = match crate::sdk_auth::sdk_base_url_for_config(&config) {
                Some(base_url) => {
                    task_executor.with_execution_sdk(Arc::clone(&sdk_tokens), base_url)
                }
                None => task_executor,
            };
            #[cfg(feature = "test-support")]
            let task_executor = match options.launch_probe {
                Some(probe) => task_executor.with_launch_probe(probe),
                None => task_executor,
            };
            let task_executor = Arc::new(task_executor);
            let executor_abort_handle = task_executor.start();
            let task_controller: Arc<dyn TaskController> = task_executor.clone();
            (Some(task_controller), Some(executor_abort_handle))
        } else {
            (None, None)
        };
        background_abort_handles.extend(executor_abort_handle);
        let background_session_store_trait: Arc<dyn SessionStore> = background_session_store;

        let channel_router = if real_hosted {
            let registry = build_channel_registry_snapshot(background_channel_store.as_ref())
                .await
                .context("load real-hosted channel registry through worker database")?;
            Arc::new(build_outbound_only_router(&registry))
        } else {
            build_initial_channel_router_from_store(background_channel_store.as_ref()).await
        };

        // M2 (Telegram-Chat): build the platform-bot connector, binding
        // store, and start-token signer.  Production paths read the bot
        // token from `ServerConfig::platform_bot_token_source` and
        // construct a `RealTelegramApiClient`.  Tests usually leave
        // `platform_bot_token_source` unset and inject a
        // `MockTelegramApiClient` via `Server::with_platform_telegram_client`.
        let platform_telegram_client = build_platform_telegram_client(&config)?;
        let (
            chat_bindings,
            background_chat_bindings,
            chat_room_bindings,
            background_chat_room_bindings,
            chat_rbac_store,
            background_chat_rbac_store,
        ) = if real_hosted {
            (
                Arc::new(ah_bot_manager::ChatBindingStore::for_database(db.clone())),
                Arc::new(ah_bot_manager::ChatBindingStore::for_background_database(
                    background_db.clone(),
                )),
                Arc::new(ah_bot_manager::ChatRoomBindingStore::for_database(
                    db.clone(),
                )),
                Arc::new(
                    ah_bot_manager::ChatRoomBindingStore::for_background_database(
                        background_db.clone(),
                    ),
                ),
                Arc::new(ah_bot_manager::ChatRbacStore::for_database(db.clone())),
                ah_bot_manager::ChatRbacStore::for_background_database(background_db.clone()),
            )
        } else {
            let bindings = Arc::new(ah_bot_manager::ChatBindingStore::new(db.clone()));
            let room_bindings = Arc::new(ah_bot_manager::ChatRoomBindingStore::new(db.clone()));
            let rbac_store = Arc::new(ah_bot_manager::ChatRbacStore::new(db.clone()));
            (
                Arc::clone(&bindings),
                bindings,
                Arc::clone(&room_bindings),
                room_bindings,
                Arc::clone(&rbac_store),
                (*rbac_store).clone(),
            )
        };

        // Notification-Routing A.10b: reach the user where they are. One
        // CommunicationChannel sink per connected chat channel, and the
        // escalation engine — the presence-aware walk over the user's reach
        // order and failover execution — installed on the shared sink
        // registry so every router consults it, with its sweep spawned for
        // the process's lifetime. Live screens start empty (A.10a feeds
        // them); push devices come from the store; the last-seen chat
        // channel from the background binding store (the sweep runs outside
        // any request).
        if let (Some(store), Some(resolver)) = (&notification_routes, &notification_resolver) {
            crate::notification_reach::register_channel_sinks(&channel_router, &notification_sinks);
            notification_sinks.register(Arc::new(ah_notification_routing::ScreenSink::new(
                notification_screen_hub.clone(),
            )) as Arc<dyn ah_notification_routing::Sink>);
            let channels: Arc<dyn ah_notification_routing::ChannelPresence> =
                Arc::new(crate::notification_reach::BindingChannelPresence::new(
                    background_chat_bindings.clone(),
                ));
            let tracker: Arc<dyn ah_notification_routing::PresenceTracker> =
                Arc::new(ah_notification_routing::HubPresenceTracker::new(
                    notification_screens.clone(),
                    store.clone(),
                    Some(channels),
                ));
            let escalator = Arc::new(ah_notification_routing::Escalator::new(
                store.clone(),
                notification_sinks.clone(),
                resolver.clone(),
                tracker,
                None,
            ));
            notification_sinks.set_escalator(&escalator);
            let _escalation_sweep =
                escalator.spawn(ah_notification_routing::DEFAULT_ESCALATION_INTERVAL);
        }

        let chat_rbac_policy = Some(Arc::new(crate::chat_rbac::ChatRbacPolicy::new(
            background_chat_rbac_store,
        )));
        let chat_roles_lookup: Option<Arc<dyn crate::chat_rbac::PlatformRolesLookup>> =
            platform_telegram_client.as_ref().map(|api| {
                Arc::new(crate::chat_rbac::TelegramRolesLookup::new(api.clone()))
                    as Arc<dyn crate::chat_rbac::PlatformRolesLookup>
            });
        let start_token_signer = Arc::new(
            ah_bot_manager::StartTokenSigner::generate()
                .map_err(|e| anyhow::anyhow!("failed to generate StartTokenSigner key: {e}"))?,
        );
        let start_token_seen = Arc::new(ah_bot_manager::DbJtiSeenSet::new(background_db.clone()));

        // Slack-Chat M1: store for `chat_org_installs` rows.  Empty
        // at boot — populated by M2's OAuth handler or by tests.  On the
        // real-hosted plane the relation is under the forced tenant floor
        // (Hosted-Tenant-Isolation class R): the request-scoped store signs
        // every operation for the install's organization and refuses the
        // lookups that name none.
        let chat_org_installs_store = Arc::new(if real_hosted {
            ah_bot_manager::ChatOrgInstallStore::for_database(db.clone())
        } else {
            ah_bot_manager::ChatOrgInstallStore::new(db.clone())
        });

        // GitHub-Channel M1: stores for project bindings + webhook
        // delivery dedup.  Empty at boot.
        let chat_project_bindings_store =
            Arc::new(ah_bot_manager::ChatProjectBindingStore::new(db.clone()));
        let chat_webhook_deliveries_store =
            Arc::new(ah_bot_manager::ChatWebhookDeliveryStore::new(db.clone()));

        // Slack-Chat M3: wire the production-shaped Slack dispatcher
        // by default so the webhook handler routes inbound through
        // the chat-type branch + binding lookup + attention classifier
        // even without explicit per-test wiring.  Tests that want to
        // pin a scripted handler overwrite `state.slack_dispatcher`
        // before booting the server.
        let chat_picker_state = crate::channel_inbound::PickerState::new();
        let slack_default_handler: Arc<dyn crate::channel_inbound::MessageHandler> =
            Arc::new(crate::channel_inbound::AckHandler);
        let slack_dispatcher: Arc<dyn crate::slack_inbound::SlackInboundDispatcher> =
            Arc::new(crate::slack_inbound::ProductionSlackDispatcher::new(
                db.clone(),
                ah_local_db::TenantContext::default(),
                background_chat_bindings.clone(),
                background_chat_room_bindings.clone(),
                start_token_signer.clone(),
                start_token_seen.clone() as Arc<dyn ah_bot_manager::JtiSeenSet>,
                slack_default_handler,
                chat_picker_state.clone(),
            ));

        let branch_maintenance_tracked_refs = Arc::new(
            config
                .starting_point
                .as_ref()
                .and_then(|starting_point| starting_point.tracked_refs.clone())
                .unwrap_or_default(),
        );
        let github_per_install_concurrency = config.github_per_install_concurrency;
        let enrollment_service = build_enrollment_service(&config, Arc::clone(&db)).await?;
        // Inbound Email M2: the inbound message API keeps its replay state in
        // the serving database (like the enrollment JTI store), so replicas
        // sharing it share replay protection. A malformed `[inbound-email]`
        // section refuses startup rather than running with surprising limits.
        let inbound_email = crate::inbound_email::InboundEmailApi::from_config(
            &config.inbound_email,
            config.inbound_email_keys.clone(),
            config.inbound_email_relay.clone(),
            Arc::clone(&db),
        )
        .map_err(anyhow::Error::msg)
        .context("configuring the inbound message API")?;
        // Inbound Email M3: the login mailboxes keep their registry, pending
        // logins and (sealed) held login mail in the serving database, so
        // every replica sharing it receives mail for logins any replica
        // opened, and a restart loses none.
        let inbound_login_mailboxes = Arc::new(
            crate::inbound_email::handlers::build_login_mailboxes(
                Arc::clone(&db),
                config.inbound_login_mail_key.clone(),
                inbound_email.settings().address_template.is_some(),
            )
            .map_err(anyhow::Error::msg)
            .context("configuring the inbound login mailboxes")?,
        );
        let executor_session_router: Option<
            Arc<dyn crate::executor_routing::ExecutorSessionRouter>,
        > = config.platform.byo_executor_enabled.then(|| {
            Arc::new(crate::executor_routing::DurableExecutorRouter::for_database(Arc::clone(&db)))
                as Arc<dyn crate::executor_routing::ExecutorSessionRouter>
        });
        // Org-Context M3 (Stage 2): the production grantee resolver reads the
        // authenticated principal + the workspace org.toml + DB chat bindings —
        // never request headers. Constructed here (before `db` is moved into the
        // struct) so it shares the same database handle.
        let grantee_resolver: Arc<dyn crate::grantee_resolver::GranteeResolver> = Arc::new(
            crate::grantee_resolver::DefaultGranteeResolver::new(db.clone()),
        );

        let chat_history_keys =
            crate::state::production_chat_history_keys(config.chat_history_key_storage);
        // SDS6: data-endpoint reads are budgeted, masked and audited; bursts
        // and step-up lockouts reach the deployment owner's inbox when the
        // notification store is wired, the daemon log otherwise.
        let data_access_alerts: Arc<dyn crate::data_access::DataAccessAlerts> =
            match (&notification_routes, &notification_resolver) {
                (Some(store), Some(resolver)) => {
                    let org_id =
                        ah_local_db::TenantContext::default().org_id().as_str().to_string();
                    let router =
                    ah_notification_routing::BasicNotificationRouter::with_resolver_and_awaiters(
                        store.clone(),
                        notification_sinks.clone(),
                        resolver.clone(),
                        notification_awaiters.clone(),
                        org_id.clone(),
                    );
                    Arc::new(crate::data_access::NotificationAlerts::new(
                        Arc::new(router),
                        org_id,
                    ))
                }
                _ => Arc::new(crate::data_access::LogAlerts),
            };
        // The UI credential store carries the WebUI password sign-in (§3.9), whose
        // hash lives beside the daemon database.
        let ui_auth = Arc::new(
            crate::data_auth::UiAuth::with_sign_in(
                config.webui_password_path.clone(),
                config.webui_sign_in.clone(),
            )
            .with_web_sessions(config.webui_session.clone()),
        );
        // WSIGN-AREQ3: browsers' web sessions are kept in this server's own
        // database, so a restart signs no one out. The table belongs to the
        // single-user server, whose owner every session signs in as; a
        // multi-tenant server signs browsers in through the platform, so its
        // web sessions (if any) stay in memory.
        if matches!(
            config.deployment_mode,
            crate::config::DeploymentMode::SingleUser
        ) {
            let store = Arc::new(crate::webui_session::DatabaseWebSessions(Arc::clone(&db)));
            match ui_auth.web_sessions().attach(store).await {
                Ok(loaded) => tracing::info!(loaded, "loaded the WebUI sessions"),
                Err(error) => tracing::error!(
                    error = %error,
                    "could not load the WebUI sessions; browsers must sign in again"
                ),
            }
        }
        // WSIGN-AREQ5: a loopback proxy is trusted for everything that connects
        // over loopback, including the agents on this host, which could then
        // name any client address (and so any throttle bucket) themselves.
        if config
            .webui_session
            .trusted_proxies
            .iter()
            .any(|proxy| proxy.to_canonical().is_loopback())
        {
            tracing::warn!(
                "webui.trusted-proxies trusts a loopback address: every local process can set \
                 X-Forwarded-For and X-Forwarded-Proto; prefer a proxy address no local agent uses"
            );
        }
        // Department SaaS Connectors M3: the connector proposal directory and
        // its approver credential exist before any request
        // (`handlers::proposals::initialize_configured_approver_credential`).
        crate::handlers::proposals::initialize_configured_approver_credential(&config);
        let step_up_factors = match &config.step_up_factors_path {
            Some(path) => crate::data_access::step_up::StepUpFactorStore::open(path.clone()),
            None => crate::data_access::step_up::StepUpFactorStore::in_memory(),
        };
        if step_up_factors.is_corrupt() {
            tracing::error!(
                "the step-up factor file is unreadable or malformed; step-up by passphrase or \
                 passkey is unavailable until it is fixed or removed"
            );
        }
        endpoint_brokers.set_alerts(Arc::clone(&data_access_alerts));
        let data_access = Arc::new(
            crate::data_access::DataAccess::new(
                config.data_access_policy.clone(),
                step_up_factors,
                ah_user_presence::SystemUserPresence::shared(),
                data_access_alerts,
            )
            .with_endpoint_approvals(endpoint_approvals)
            // SDS9: the history adapters resolve their accounts' credentials
            // from the same vault as the endpoint brokers.
            .with_history_sync(
                crate::history_sync::HistorySync::new(
                    endpoint_credentials,
                    ah_history_adapters::AdapterOptions {
                        apple_messages_helper: config.history_store_reader.clone(),
                        ..ah_history_adapters::AdapterOptions::default()
                    },
                )
                // FHA-M8 (G5): with peers, one sync per account across the
                // hub, under a database lease.
                .with_replica_lease(config.replica.as_ref().map(|replica| {
                    crate::history_sync::SyncLease {
                        leases: ah_local_db::SingletonLeaseStore::new(
                            db.pool(),
                            replica.deployment_id.clone(),
                        ),
                        node_id: replica.node_id.clone(),
                        ttl_secs: replica.node_lease_ttl_secs(),
                        renew_every: replica.renew_interval(),
                    }
                })),
            ),
        );
        // Every session's prompt-cache warmth estimate (Inbox Prioritization
        // M2): fed by the session store's events, the learned-lifetime
        // samples and the account plan states of this database. Neither is
        // read or written on the real-hosted plane, whose request login holds
        // no authority over those tables (`REAL_HOSTED_UNSERVED_TENANT_TABLES`).
        let cache_warmth = {
            let mut builder = crate::cache_warmth::CacheWarmthTracker::builder()
                .agent_env(
                    config
                        .execution
                        .agent_env_overrides
                        .iter()
                        .map(|(key, value)| (key.as_str(), value.as_str())),
                )
                .recordings_dir(config.recordings_dir.clone())
                // The estimate's warm / expiring boundary is the inbox's.
                .reach_margin(config.inbox.selector.reach_margin);
            if !real_hosted {
                builder = builder
                    .gap_samples(Arc::new(crate::cache_warmth::DatabaseGapSamples::new(
                        Arc::clone(&db),
                    )))
                    .plan_states(
                        Arc::new(crate::cache_warmth::DatabasePlanStates::new(Arc::clone(
                            &db,
                        ))),
                        Some(Arc::clone(db.account_limit_changes())),
                    )
                    // An open session idle for longer than an hour is
                    // installed cold, no history read (HF-cold-open).
                    .session_activity(Arc::new(crate::cache_warmth::DatabaseSessionActivity::new(
                        Arc::clone(&db),
                    )));
            }
            // An account's auth mode: this server's own credential registry
            // first, then the limit provider its account limits name, which
            // on a hub covers the accounts a remote proxy host pushed (a
            // remote-mode fleet session's serving account is one of those).
            let mut auth_modes: Vec<Arc<dyn crate::cache_warmth::AccountAuthModes>> = Vec::new();
            if let Some(registry) = config.credential_registry.clone() {
                auth_modes.push(Arc::new(crate::cache_warmth::RegistryAuthModes::new(
                    registry,
                )));
            }
            if !real_hosted {
                auth_modes.push(Arc::new(crate::cache_warmth::DatabaseAuthModes::new(
                    Arc::clone(&db),
                )));
            }
            if !auth_modes.is_empty() {
                builder =
                    builder.auth_modes(Arc::new(crate::cache_warmth::ChainedAuthModes(auth_modes)));
            }
            builder.build()
        };
        cache_warmth.watch_store(&session_store_trait);
        // HHP-M4 F7: one router hands each warmth update to its session's
        // topic, so a follower wakes for its own session's updates only.
        // A serving hub only, as the eviction above.
        if let Some(topics) = session_store_trait.active_sessions().filter(|_| start_executor) {
            let router = topics.spawn_warmth_router(cache_warmth.subscribe());
            background_abort_handles.push(router.abort_handle());
        }
        // What each session waits on, for the inbox (Inbox Prioritization M4).
        let inbox = crate::inbox::InboxTracker::new(config.inbox.clone());
        // A single-user server's inbox reads each session's persisted wait
        // state instead of folding it here (milestone M16).
        if crate::wait_state::kept_on(&config) && session_store_trait.wait_state_stream().is_some()
        {
            inbox.read_rows();
        }
        inbox.watch_store(&session_store_trait);
        // Milestone AL19b: the passive agent-output collector records the
        // agents' limit messages from session output, on a device daemon
        // only (it has a device id to record them under) and never on the
        // hosted plane, whose logins cannot reach the account-limit tables.
        if let Some(device_id) = crate::account_limits::agent_output::observer_device_id(
            config.account_limits_device_id.as_deref(),
            real_hosted,
        ) {
            use crate::account_limits::agent_output::{
                AgentLimitMessageObserver, LocalMessageClock, ObserverDeps,
            };
            use crate::account_limits::breakage::{BreakageOutbox, DaemonOutbox};
            let breakage = config
                .breakage_reports
                .clone()
                .map(|service| Arc::new(DaemonOutbox(service)) as Arc<dyn BreakageOutbox>);
            AgentLimitMessageObserver::new(ObserverDeps {
                database: Arc::clone(&db),
                org_id: ah_local_db::DEFAULT_TENANT_ID.to_string(),
                device_id,
                clock: Arc::new(LocalMessageClock),
                breakage,
            })
            .watch_store(&session_store_trait);
        }
        let credentials = crate::registry_credentials_provider::provider_for(&config, &db);
        // The payment methods Agent Harbor fills from (APR-AREQ5): the vault of
        // the daemon's credential registry, unless the configuration names a
        // store. Read from `AppState::config` by the surface handlers.
        let mut config = config;
        if config.payment_methods.is_none() {
            config.payment_methods = config.credential_registry.as_ref().and_then(|registry| {
                let dir = registry.storage_dir().ok()?;
                Some(
                    Arc::new(crate::payment_methods::VaultPaymentMethods::from_environment(dir))
                        as crate::payment_methods::SharedPaymentMethods,
                )
            });
        }
        // The history vault the chat-history import opens bundles with (HSS6,
        // HSS-AREQ10): the vault of the daemon's credential registry, unless
        // the configuration names one.
        if config.chat_history_vault.is_none() {
            config.chat_history_vault = config.credential_registry.as_ref().and_then(|registry| {
                let dir = registry.storage_dir().ok()?;
                Some(Arc::new(
                    crate::handlers::chat_history_import::ChatHistoryVault::from_environment(dir),
                ))
            });
        }
        // The facts the credential status reads (operator decision R): the
        // same vault, read through a cache, unless the configuration names a
        // reader.
        if config.service_credential_facts.is_none() {
            config.service_credential_facts =
                config.credential_registry.as_ref().and_then(|registry| {
                    let dir = registry.storage_dir().ok()?;
                    Some(Arc::new(
                        crate::service_credential_status::VaultServiceCredentialFacts::from_environment(dir),
                    )
                        as crate::service_credential_status::SharedServiceCredentialFacts)
                });
        }
        let context_asks = Arc::new(crate::context_asks::ContextAskBroker::with_poller_fresh(
            config.context_poller_fresh,
        ));
        let state = AppState {
            db,
            background_db,
            badge_service_pool,
            voice_rings: crate::voice_engine::VoiceCalls::new(&config.voice_call),
            voice_endpoints: std::sync::Arc::new(crate::voice_endpoints::VoiceEndpoints::default()),
            config,
            chat_history_keys,
            session_index: Default::default(),
            marketplace_catalog: Arc::new(crate::state::MarketplaceCatalogState::new()),
            canvas_replay: Arc::new(crate::handlers::canvas_replay::CanvasReplayStore::new()),
            credentials,
            session_store: session_store_trait,
            background_session_store: background_session_store_trait,
            agentharborfs_snapshots,
            task_controller,
            agent_catalog,
            mock_control_state: None,
            starting_point_provider: None,
            starting_point_ownership: Arc::new(crate::state::StartingPointOwnershipRegistry::new()),
            branch_maintenance_service: Some(branch_maintenance_service),
            branch_maintenance_tracked_refs,
            branch_maintenance_shutdown_tx: std::sync::Arc::new(std::sync::Mutex::new(None)),
            // EMPTY, not `with_standard_hosts()`. That helper seeds from
            // `MockHostRegistry::standard_multi_os()`, so the production server
            // advertised fictional hosts — `linux-01`, `linux-02`, `macos-01`
            // — and `GET /api/v1/executors` reported machines that do not
            // exist. Fleet assignment could then only ever "succeed" against
            // them, while a genuinely enrolled executor was unplaceable. Real
            // executors register themselves when they claim their gateway.
            host_registry: Arc::new(crate::fleet_assignment::DynamicHostRegistry::new()),
            enrollment_service,
            sandbox_host_capacity: Arc::new(
                crate::sandbox_defaults::SystemSandboxHostCapacityProvider,
            ),
            server_port: None,
            ahr_event_writers,
            tray_metrics: None,
            fleet_balance: None,
            fleet_remedy_events: Default::default(),
            multi_server_tray: None,
            servers_catalog_observer: None,
            task_context_files: Arc::new(crate::state::TaskContextFileRegistry::new()),
            pdf_renderer: None,
            browser_hosts: None,
            direct_sessions: Arc::default(),
            handoff_hosts: Arc::default(),
            onboarding: None,
            daemon_channels: Default::default(),
            session_presence: Default::default(),
            sdk_tokens,
            session_listener,
            session_exporters: Arc::default(),
            ui_auth,
            data_access,
            person_credentials: Default::default(),
            approval_front_end_challenges: Default::default(),
            approval_surface_hosts: Default::default(),
            editor_windows: Arc::new(crate::state::EditorWindowRegistry::new()),
            workspace_events: Default::default(),
            side_effects,
            cache_warmth,
            proxy_usage: Default::default(),
            plan_worth: Default::default(),
            watch_limits: Default::default(),
            context_asks,
            account_switches: Default::default(),
            inbox,
            reconnect_window: Default::default(),
            checkpoint_liveness: Default::default(),
            upgrade_marks: Default::default(),
            voice_always_on: Arc::new(crate::state::VoiceAlwaysOnStore::new()),
            voice_calls: Arc::new(crate::state::VoiceCallStore::new()),
            manager_thinking_assistants: Arc::new(
                crate::state::ManagerThinkingAssistantStore::new(),
            ),
            hosted_platform: Arc::new(crate::state::HostedPlatformStore::new()),
            channel_router,
            channel_store,
            background_channel_store,
            data_key_manager,
            platform_telegram_client,
            chat_bindings,
            background_chat_bindings,
            chat_room_bindings,
            background_chat_room_bindings,
            chat_workspace_access: None,
            chat_workspace_list: None,
            chat_picker_state,
            chat_attention_classifier: None,
            chat_rbac_policy,
            chat_rbac_store,
            chat_roles_lookup,
            start_token_signer,
            start_token_seen,
            webhook_inboxes: Arc::new(ah_bot_manager::WebhookInboxRegistry::new()),
            telegram_api_per_row: None,
            channel_change_notifier: Arc::new(ah_bot_manager::LocalBroadcast::new()),
            chat_org_installs: chat_org_installs_store,
            slack_dispatcher: Some(slack_dispatcher),
            slack_api_per_row: None,
            chat_project_bindings: chat_project_bindings_store,
            chat_webhook_deliveries: chat_webhook_deliveries_store,
            // GitHub-Channel M1: dispatcher is `None` by default at
            // boot so the webhook handler 200-accepts inbound deliveries
            // (after dedup + signature) until tests inject a
            // `ScriptedGitHubDispatcher` (M1) or production wires the
            // `ProductionGitHubDispatcher` (M2).
            github_dispatcher: None,
            github_api_per_row: None,
            github_api_client: None,
            // GitHub-Channel M3: per-installation concurrency limiter
            // registry + shared pause-state.  Always populated;
            // production wires the same registry + state into the
            // RealGitHubApiClient via `with_state` so the webhook
            // handler and the API client agree on which install is
            // paused right now.
            github_limiter_registry: std::sync::Arc::new(
                ah_bot_manager::GitHubLimiterRegistry::new(github_per_install_concurrency),
            ),
            github_pause_state: std::sync::Arc::new(ah_bot_manager::GitHubPauseState::new()),
            // GitLab-Channel M1: dispatcher + per-row resolver +
            // shared client are all `None` by default at boot so the
            // webhook handler 200-accepts inbound deliveries (after
            // dedup + signature) until tests inject a
            // `ScriptedGitLabDispatcher` (M1) or production wires the
            // M2+ variant.
            gitlab_dispatcher: None,
            gitlab_api_per_row: None,
            gitlab_api_client: None,
            gitlab_install_states: crate::handlers::gitlab_oauth::GitLabInstallStateStore::new(),
            // GitLab-Channel M3: refresh-coalescing locks + reauth
            // queue.  Always populated; tests can introspect the queue
            // depth via [`GitLabReauthQueue::queue_len`].
            gitlab_refresh_locks: std::sync::Arc::new(
                crate::gitlab_inbound::GitLabRefreshLocks::new(),
            ),
            gitlab_reauth_queue: std::sync::Arc::new(
                crate::gitlab_inbound::GitLabReauthQueue::new(),
            ),
            // Linear-Channel M1: dispatcher + per-row resolver +
            // shared client all `None` by default so the webhook
            // handler 200-accepts inbound deliveries (after dedup +
            // signature) until tests inject a
            // `ScriptedLinearDispatcher` (M1) or production wires the
            // M2+ variant.
            linear_dispatcher: None,
            linear_api_per_row: None,
            linear_api_client: None,
            // Linear-Channel M2: install state store always populated.
            linear_install_states: crate::handlers::linear_oauth::LinearInstallStateStore::new(),
            github_install_states: crate::handlers::github_oauth::GithubInstallStateStore::new(),
            slack_install_states: crate::handlers::slack_oauth::SlackInstallStateStore::new(),
            // Linear-Channel M3: complexity tracker + throttle queue +
            // refresh-coalescing locks always populated.  Tests
            // override the tracker via state mutation (small budget,
            // pre-seeded windows) or by reassigning the Arc post-boot.
            linear_complexity_tracker: std::sync::Arc::new(
                ah_bot_manager::LinearComplexityTracker::new(),
            ),
            linear_throttle_queue: std::sync::Arc::new(ah_bot_manager::LinearThrottleQueue::new()),
            linear_refresh_locks: std::sync::Arc::new(
                crate::linear_inbound::LinearRefreshLocks::new(),
            ),
            // Email-Channel M1: dispatcher + per-row resolver default
            // to `None` so the boot path does not spawn a
            // `MailboxPollLoop` task.  Tests wire both fields after
            // calling `into_state` and BEFORE calling
            // `Server::with_state`.
            email_dispatcher: None,
            email_api_per_row: None,
            // Email-Channel M3: quarantine store always present.  The
            // DMARC enforcer pushes onto it; the admin endpoint reads
            // from it.
            email_quarantine: std::sync::Arc::new(crate::email_inbound::QuarantineStore::new()),
            inbound_email,
            inbound_login_mailboxes,
            email_supervisor: None,
            // WhatsApp-Channel M1: dispatcher + per-row resolver
            // default to `None` so the webhook handler 200-accepts
            // inbound deliveries (after dedup + signature) until
            // tests inject a `ScriptedWhatsAppDispatcher`.  The
            // session-window tracker is always populated so any
            // inbound dispatch can bump its per-recipient timestamp.
            whatsapp_dispatcher: None,
            whatsapp_api_per_row: None,
            whatsapp_session_tracker: std::sync::Arc::new(
                ah_bot_manager::SessionWindowTracker::new(),
            ),
            // WhatsApp-Channel M3: fresh in-memory rate-limit state +
            // metrics registry (per-install counters).  Empty at boot;
            // populated by the webhook + dispatcher on the hot path.
            whatsapp_rate_limit: std::sync::Arc::new(ah_bot_manager::WhatsAppRateLimitState::new()),
            whatsapp_metrics: std::sync::Arc::new(
                crate::whatsapp_inbound::WhatsAppMetricsRegistry::new(),
            ),
            // IRC-Channel M1: dispatcher + supervisor default to `None`
            // so the boot path does not open a persistent IRC TCP
            // connection.  Tests wire `irc_dispatcher` after calling
            // `into_state` and BEFORE calling `Server::with_state`; the
            // supervisor is constructed by `Server::with_state` when an
            // active IRC install + dispatcher are both present.
            irc_dispatcher: None,
            irc_supervisor: None,
            // IRC-Channel M3: leave the API client + flood limiter
            // as `None` so the supervisor falls back to defaults
            // derived from `ServerConfig`.  Tests override either to
            // inject a custom client or a tighter limiter.
            irc_api_client: None,
            irc_flood_limiter: None,
            // Zulip-Channel M1: dispatcher + per-row resolver default
            // to `None` so the webhook handler 200-accepts inbound
            // deliveries (after dedup + URL-secret validation) until
            // tests inject a `ScriptedZulipDispatcher`.
            zulip_dispatcher: None,
            zulip_api_per_row: None,
            // Zulip-Channel M3: the supervisor is wired by
            // `Server::bind` when the dispatcher + resolver are present
            // and at least one install opts in to event_queue transport.
            zulip_supervisor: None,
            // Matrix-Channel M1: dispatcher + per-row resolver default
            // to `None` so the boot path does not spawn the
            // `MatrixSyncSupervisor` (and thus no long-poll connection
            // to a homeserver).  Tests inject a
            // `ScriptedMatrixDispatcher` after calling `into_state` and
            // BEFORE calling `Server::with_state`.
            matrix_dispatcher: None,
            matrix_api_per_row: None,
            matrix_sync_worker: None,
            // Notification-Routing A.1 — see top of `build` for the wiring.
            notification_routes,
            // Notification-Routing A.2 — registry built above; populated
            // with the WebUI inbox sink when the store is wired.
            notification_sinks,
            // Notification-Routing A.3 — resolver built alongside the
            // store; `Some(_)` exactly when the store is `Some(_)`.
            notification_resolver,
            // Notification-Routing A.6 — shared awaiters registry
            // threaded through every per-request router.
            // Notification-Routing A.10c — the Web Push provider, when a VAPID key is configured.
            notification_webpush,
            // Notification-Routing A.10a — the live attention state the tracker reads.
            notification_screens,
            // Notification-Routing A.10d — the per-client notification streams.
            notification_screen_hub,
            notification_awaiters,
            // AMPA v1.1 E.2 — manifest store starts empty.  The
            // discovery loader (E.4) will populate it at startup;
            // until then in-tree adapters fall through to the v1
            // default ("no required executor features"), which is
            // the answer the placement-info endpoint returns.
            ampa_manifest_store: ah_ampa_placement::ManifestStore::new(),
            // Delegated Agent Layer (Phase F.4): `None` at boot.  The
            // production wiring (real SandboxProvisioner backed by the
            // AH sandbox catalog) ships in a follow-up milestone; the
            // F.4 sessions REST endpoints surface 503 until then.
            // Tests populate this field via `AppState` mutation after
            // calling `into_state` and BEFORE `Server::with_state`.
            delegated_agent_session_runtime: None,
            // Executor-Enrollment M14/M15 — presence registry is always
            // present so the heartbeat endpoint and the periodic tick
            // task have a single home.  Production config will be
            // wired by the daemon startup path; tests typically swap to
            // a tight-for-tests config via direct AppState mutation
            // before `Server::with_state`.
            executor_presence: std::sync::Arc::new(
                crate::executor_presence::ExecutorPresenceRegistry::new(
                    crate::executor_presence::PresenceConfig::production(),
                ),
            ),
            // M7-BYO1 uses the durable assignment/command router only when the
            // hosted deployment explicitly enables BYO placement. Local/OSS
            // defaults remain unchanged; tests may still inject the static
            // co-resident router.
            executor_session_router,
            // Legacy-Retirement-Integration LR1: default to the
            // `NullActivator` so any dispatch path that consults the
            // hook without the platform wiring surfaces a clear
            // "not configured" error.  The CLI's `ah server start`
            // path swaps this for a platform-specific impl (systemd
            // on Linux, launchd on macOS, SCM on Windows).
            executor_activator: crate::service_activator::null_activator(),
            executor_activation_wait: std::time::Duration::from_secs(30),
            // Phase F.10: `None` at boot. The production wiring
            // (ProductionOutboundTransport over a DB-backed
            // InstallResolver) ships in a follow-up milestone once
            // the per-channel-type senders are wired (G/H/J). Tests
            // inject a TestOutboundTransport via post-build AppState
            // mutation.
            delegated_agent_outbound_transport: None,
            // Phase F.10: paired writer. When `None`, the REST
            // handler skips the send-on-approve path and only
            // flips the draft row's decision (legacy F.9 behavior).
            delegated_agent_outbound_audit_writer: None,
            // Phase F.13 follow-on: cost-budget notification sink.
            // `None` at boot keeps the durable-flag-only behavior
            // until production wiring constructs a real router; tests
            // inject a recording mock via post-build AppState
            // mutation.
            cost_budget_notifier: None,
            suggestion_notifier: None,
            // Session-Sharing M11: OSS default = no metering / no enforced-SSO
            // overlay. The commercial platform package injects these seams.
            share_meter: None,
            grantee_sso_gate: None,
            switch_os: None,
            // Phase S.4: wakeup channel for the Scheduled Tasks
            // runtime.  `None` at boot; populated by `Server::bind`
            // when it spawns the Runner.  PATCH handlers skip the
            // wake-up step when this is `None` so the Runner picks up
            // the change on its next poll instead.
            scheduled_tasks_wakeup_tx: None,
            practice_resources: Default::default(),
            scheduled_tasks_clock: std::sync::Arc::new(
                ah_scheduled_tasks_runtime::SystemClock::new(),
            ),
            // Phase S.4 follow-on: shutdown channel for the
            // Scheduled Tasks runtime.  Wrapped in `Arc<Mutex<>>` so
            // `Server::shutdown` can `take()` the sender without
            // requiring `&mut AppState` (AppState clones into every
            // handler).  Populated by `Server::with_state` when the
            // Runner is spawned; `None` after the shutdown signal
            // fires or when no Runner was started.
            scheduled_tasks_shutdown_tx: std::sync::Arc::new(std::sync::Mutex::new(None)),
            // LR3: default to the unconfigured launcher so a request
            // to `/vm-sessions/launch` against a misconfigured server
            // surfaces a clear 503 instead of timing out on the
            // presence-poll step.  The `ah server start` wiring swaps
            // this for a real Tart-backed launcher.
            vm_session_launcher: crate::vm_session_launcher::unconfigured_launcher(),
            sandbox_jobs: Default::default(),
            cloud_capture: Default::default(),
            ask_service: crate::ask_service::unconfigured_ask_service(),
            ask_accounting: std::sync::Arc::new(crate::ask_service::AskAccounting::default()),
            graph_admission: std::sync::Arc::new(crate::task_graph::AlwaysFunded),
            placements: std::sync::Arc::new(crate::placement::PlacementRegistry::new()),
            active_vm_session_launches: std::sync::Arc::new(tokio::sync::Mutex::new(
                std::collections::HashMap::new(),
            )),
            admission: None,
            safety_controller: None,
            sudo_approvals: crate::sudo_approvals::SudoApprovalBridge::new(),
            domain_approvals: crate::domain_approvals::DomainApprovalBridge::new(),
            grantee_resolver,
            capability_registry: std::sync::Arc::new(capability_registry),
        };

        // Notification-Routing A.6: spawn the TTL reaper when the store
        // is wired.  The reaper sweeps notifications past `expires_at`
        // on a 30-second cadence, transitioning them to Expired and
        // cancelling any in-flight `publish_and_await` futures; an expired
        // digest's responsibility is restated to its holder
        // (Agent-Notification-Channel.md ANC-AREQ3).  The JoinHandle is
        // intentionally dropped — the reaper runs for the lifetime of the
        // process.  Tests that need deterministic expiry call
        // `TtlReaper::run_once` directly via the typed API.
        if let Some(store) = state.notification_routes.as_ref() {
            let reaper = ah_notification_routing::TtlReaper::new(
                store.clone(),
                state.notification_awaiters.clone(),
            )
            .with_holder_feed(Arc::new(crate::responsibility_feed::DaemonHolderFeed {
                state: state.clone(),
            }));
            let _handle = reaper.spawn(ah_notification_routing::DEFAULT_REAPER_INTERVAL);
        }

        // Best-effort: pick up adapter manifests from
        // $AH_AMPA_MANIFEST_DIR when set so operators can drop
        // external-adapter manifests onto disk without rebuilding.
        if let Err(e) = state.ampa_manifest_store.load_from_env() {
            tracing::warn!(error = %e, "AMPA manifest discovery (env) failed");
        }

        // The recording summaries the session list and the inbox read
        // (Session-Activity-States.md § "Recording summaries are kept as
        // recordings are written"): kept from here on, and backfilled now.
        crate::recording_summaries::start(&state);
        // The session lifecycle journal continues from before the restart
        // (HHP-M3 L9): its epoch and replay window, and the changes made to
        // the sessions it published as active while the server was down. A
        // daemon following the feed reconnects with its cursor instead of
        // resyncing. Boxed: a debug build's start-up frame is near the 2 MiB
        // stack limit (`issues/2026-10-18-debug-build-tokio-worker-threads-run-server-tasks-near-their-2-mib-stack.org`).
        Box::pin(crate::session_lifecycle_persist::restore(&state)).await;
        // Its records name each session's executor when they are published
        // (L9): the router reports its routes from now on, and the open
        // placements are entered.
        Box::pin(crate::session_lifecycle_persist::index_executors(&state)).await;
        // The stored session reports' outcomes, which the session list
        // shows on a single-user server (Hub Hot-Path Performance L5): read
        // and watched from now on, in the background, so a list reads no
        // report file.
        if crate::handlers::sessions::allow_unscoped_sessions(&state) {
            crate::report_outcomes::ReportOutcomes::for_database(std::path::Path::new(
                &state.config.database_path,
            ));
        }
        // The roster of active sessions (HHP-M3): the sessions active before
        // this start, entered once (a task that ends when it has); it answers
        // the running list from then on.
        {
            let seed_state = state.clone();
            // Scheduled before the task is spawned, so a request that arrives
            // before the task runs waits for it (bounded) instead of finding
            // the roster unseeded (`roster::await_seed`).
            crate::roster::seed_scheduled(&seed_state);
            tokio::spawn(async move { crate::roster::seed(&seed_state).await });
        }
        // A server that runs (not a read-only replay, which starts no task and
        // writes nothing) writes the journal beside its database as it
        // changes, and compares the active sessions' rows with the roster for
        // the writers that change a row without the store.
        if start_executor {
            let persist = tokio::spawn(crate::session_lifecycle_persist::run(state.clone()));
            background_abort_handles.push(persist.abort_handle());
            let checks = tokio::spawn(crate::roster::run_row_checks(state.clone()));
            background_abort_handles.push(checks.abort_handle());
        }
        // The rows of the sessions that have none yet, or an incomplete or
        // outdated one (Session-Activity-States.md § "The wait state is kept
        // per session", "Backfill"). A read-only server runs no backfill,
        // like the executor and the other background workers it does not
        // start: it starts no background task and reads the rows it finds.
        if start_executor {
            if let Some(backfill) = crate::wait_state::start_backfill(&state) {
                background_abort_handles.push(backfill.abort_handle());
            }
        }

        if state.config.platform.byo_executor_enabled {
            let recovery_state = state.clone();
            let recovery = tokio::spawn(async move {
                crate::hosted_placement::recover_jobs(recovery_state).await;
            });
            background_abort_handles.push(recovery.abort_handle());
        }

        Ok(Self {
            state,
            background_abort_handles,
        })
    }

    /// Consume the dependency builder and return the resulting app state.
    ///
    /// Any background abort handles are intentionally dropped here. Full
    /// servers use `into_state_with_abort_handles()` so task lifetime is tied
    /// to the serving future; this convenience remains for injected tests.
    pub fn into_state(self) -> AppState {
        self.state
    }

    /// Consume the dependency builder, returning state and abort handles for cleanup.
    ///
    /// The returned abort handles allow tests to cancel background tasks
    /// (e.g. the TaskExecutor poll loop) so the tokio runtime can shut down.
    pub fn into_state_with_abort_handles(self) -> (AppState, Vec<tokio::task::AbortHandle>) {
        (self.state, self.background_abort_handles)
    }
}

fn build_default_task_executor(
    db: Arc<Database>,
    session_store: Arc<DatabaseSessionStore>,
    config: &ServerConfig,
    background_database_path: &str,
    branch_maintenance_service: Arc<BranchMaintenanceService>,
    cloud_vm_image_backend: crate::cloud_vm_image_launcher::CloudVmImageBackendSlot,
) -> TaskExecutor {
    // EX9: the real production paid-Extra entitlement source — a thin HTTP client
    // for the platform entitlement endpoint (`GET /api/v1/orgs/:org/entitlements/:sku`),
    // based at the platform commercial-API base (`platform.billing-service-url`)
    // with an optional `AH_PLATFORM_TOKEN` bearer. When no platform is configured
    // (OSS/local), every paid-Extra query is fail-closed `Unknown` (refused);
    // free Extras never consult it.
    let entitlement_source = crate::extensions_entitlement::platform_entitlement_source(config);

    let executor = TaskExecutor::with_agent_env_overrides(
        db,
        session_store,
        config.config_file.clone(),
        config.execution.agent_env_overrides.clone(),
    )
    .with_entitlement_source(entitlement_source)
    .with_expected_events_bridge(config.execution.expected_events_socket_path.clone())
    .with_provider_native_image_launcher(default_provider_native_image_launcher(
        config.starting_point.as_ref(),
        cloud_vm_image_backend,
    ))
    .with_source_only_delta_applier(Arc::new(crate::executor::RestSourceOnlyDeltaApplier::new()))
    .with_local_execution_allowed(crate::hosted_placement::local_execution_allowed(config))
    .with_other_peoples_tasks_refusal(crate::hosted_placement::other_peoples_tasks_refusal(config))
    .with_operation_execution(
        Arc::new(config.operations.clone()),
        config.operation_execution_lease,
    )
    .with_session_database(sqlite_database_file(background_database_path));
    let executor = match config.execution.max_concurrent_sessions {
        Some(max) => executor.with_max_concurrent_tasks(max),
        None => executor,
    };

    let launch_layer4_build_service = launch_layer4_build_service_for_config(
        branch_maintenance_service,
        background_database_path,
    );
    match launch_layer4_build_service {
        Some(service) => executor.with_launch_layer4_build_service(service),
        None => executor,
    }
}

fn default_provider_native_image_launcher(
    starting_point: Option<&StartingPointConfig>,
    cloud_vm_image_backend: crate::cloud_vm_image_launcher::CloudVmImageBackendSlot,
) -> Arc<dyn ProviderNativeImageLauncher> {
    let devcontainer_launcher: Arc<dyn ProviderNativeImageLauncher> =
        Arc::new(crate::devcontainer_image_launcher::DevcontainerOciImageLauncher::new());
    let local_vm_launcher = default_local_vm_image_launcher(starting_point);
    let cloud_vm_launcher = default_cloud_vm_image_launcher(cloud_vm_image_backend);
    Arc::new(
        RoutedProviderNativeImageLauncher::devcontainer_oci_local_vm_qemu_and_cloud_vm_image(
            devcontainer_launcher,
            local_vm_launcher,
            cloud_vm_launcher,
        ),
    )
}

fn default_local_vm_image_launcher(
    starting_point: Option<&StartingPointConfig>,
) -> Arc<dyn ProviderNativeImageLauncher> {
    local_vm_image_launcher_for_config(starting_point, |qemu_base_dir| {
        let orchestrator = match qemu_base_dir {
            Some(base_dir) => ah_vm::backends::qemu_kvm::QemuKvmOrchestrator::with_base_dir(
                base_dir.to_path_buf(),
            ),
            None => ah_vm::backends::qemu_kvm::QemuKvmOrchestrator::new(),
        }?;
        Ok(Arc::new(orchestrator) as Arc<dyn ah_vm::VmOrchestrator>)
    })
}

fn local_vm_image_launcher_for_config<F>(
    starting_point: Option<&StartingPointConfig>,
    build_orchestrator: F,
) -> Arc<dyn ProviderNativeImageLauncher>
where
    F: FnOnce(Option<&Path>) -> std::result::Result<Arc<dyn ah_vm::VmOrchestrator>, ah_vm::VmError>,
{
    let Some(starting_point) = starting_point else {
        return unavailable_local_vm_image_launcher(
            "no configured QEMU/KVM local-VM image launcher; live VM REST handoff support is not wired",
        );
    };

    if !starting_point.local_vm_image_launcher_enabled() {
        return unavailable_local_vm_image_launcher(
            "QEMU/KVM local-VM image launcher is disabled; set starting-point.local-vm-image-launcher.enabled=true to enable live VM REST handoff support",
        );
    }

    match build_orchestrator(starting_point.local_vm_image_launcher_qemu_base_dir()) {
        Ok(orchestrator) => Arc::new(crate::local_vm_image_launcher::LocalVmImageLauncher::new(
            orchestrator,
        )),
        Err(error) => unavailable_local_vm_image_launcher(format!(
            "configured QEMU/KVM local-VM image launcher is unavailable: {error}"
        )),
    }
}

fn unavailable_local_vm_image_launcher(
    reason: impl Into<String>,
) -> Arc<dyn ProviderNativeImageLauncher> {
    Arc::new(crate::local_vm_image_launcher::LocalVmImageLauncher::unavailable(reason))
}

fn default_cloud_vm_image_launcher(
    backend: crate::cloud_vm_image_launcher::CloudVmImageBackendSlot,
) -> Arc<dyn ProviderNativeImageLauncher> {
    Arc::new(
        crate::cloud_vm_image_launcher::CloudVmImageLauncher::with_backend_slot(
            "no configured cloud VM image launcher; cloud image starting points launch only from \
         the Agent Harbor daemon (`ah server start`), which wires its cloud launcher here",
            backend,
        ),
    )
}

fn launch_layer4_build_service_for_config(
    service: Arc<BranchMaintenanceService>,
    database_path: &str,
) -> Option<Arc<BranchMaintenanceService>> {
    shareable_launch_layer4_database_path(database_path).then_some(service)
}

fn shareable_launch_layer4_database_path(database_path: &str) -> bool {
    crate::branch_maintenance_command_builder::child_database_url(database_path).is_ok()
}

/// Build the shared `ChannelRouter` for the server at startup.
///
/// Reads every `status='active'` row from the channels table via
/// [`ChannelStore::list_for_supervisor`], decrypts the bot tokens, and
/// snapshots them into an in-memory [`ChannelRegistry`] that the existing
/// [`ChannelRouter::from_registry`] consumer path can build channels from.
///
/// M3 (post-Telegram-Chat-M3): the shared `state.channel_router` is
/// **outbound-only**.  All inbound polling is now owned by the per-bot
/// worker tasks spawned by [`ah_bot_manager::BotSupervisor`] —
/// `ChannelRouter::from_registry` would call `enable_inbound()` on every
/// constructed channel and start a competing `getUpdates` loop that
/// races the supervisor for the same long-poll cursor (whichever loop
/// wins drains the inbound message; only the supervisor's loop is wired
/// into the dispatcher, so a lost race silently drops the message and
/// no reply is ever sent).  We build the channel list manually and skip
/// the `enable_inbound` step so this router stays an outbound surface
/// only — `route_to_channel` / `send_notification` style calls still
/// work, inbound polling is the supervisor's exclusive concern.
pub async fn build_initial_channel_router_from_store(
    store: &dyn ChannelStore,
) -> Arc<ChannelRouter> {
    let registry = match build_channel_registry_snapshot(store).await {
        Ok(reg) => reg,
        Err(err) => {
            tracing::warn!(
                error = %err,
                "failed to load DB-backed channel registry; falling back to CLI-only router"
            );
            ChannelRegistry::default()
        }
    };
    Arc::new(build_outbound_only_router(&registry))
}

/// Construct a [`ChannelRouter`] from a [`ChannelRegistry`] without
/// starting any inbound long-poll tasks.  Used by the M3 server-wide
/// router (see [`build_initial_channel_router_from_store`]) and by
/// per-request tenant routers (see [`build_tenant_channel_router_from_store`])
/// so the only entity polling Telegram's `getUpdates` is the per-bot
/// worker spawned by the supervisor.
fn build_outbound_only_router(registry: &ChannelRegistry) -> ChannelRouter {
    use ah_core::communication::{CliChannel, CommunicationChannel};
    let mut channels: Vec<Box<dyn CommunicationChannel>> = vec![Box::new(CliChannel)];

    if let Some(slack_config) = registry.channels.get("slack") {
        if let Ok(slack) = ah_core::slack_channel::SlackChannel::from_config(&slack_config.config) {
            channels.push(Box::new(slack));
        }
    }
    if let Some(telegram_config) = registry.channels.get("telegram") {
        if let Ok(telegram) =
            ah_core::telegram_channel::TelegramChannel::from_config(&telegram_config.config)
        {
            channels.push(Box::new(telegram));
        }
    }
    if let Some(email_config) = registry.channels.get("email") {
        if let Ok(email) = ah_core::email_channel::EmailChannel::from_config(&email_config.config) {
            channels.push(Box::new(email));
        }
    }

    // NOTE: intentionally do NOT call `enable_inbound` on any channel.
    // Inbound polling is the supervisor's concern in M3.
    ChannelRouter::new(channels)
}

/// Build a transient [`ChannelRegistry`] snapshot from the DB.  Tokens are
/// decrypted via `reveal_token` per row (M1: single-bot, so the per-row
/// cost is negligible).  Returns the registry suitable for passing to
/// [`ChannelRouter::from_registry`] or the inbound chat dispatcher.
pub async fn build_channel_registry_snapshot(store: &dyn ChannelStore) -> Result<ChannelRegistry> {
    let mut registry = ChannelRegistry::default();
    let rows = store
        .list_for_supervisor()
        .await
        .map_err(|e| anyhow::anyhow!("ChannelStore::list_for_supervisor: {e}"))?;
    for row in rows {
        let registration = supervisor_row_to_registration(store, &row).await?;
        // M1 single-bot: last write wins on duplicate channel type.  M3
        // supervisor replaces this with proper per-bot worker fan-out.
        registry.channels.insert(row.channel_type.clone(), registration);
    }
    Ok(registry)
}

/// Build a tenant-scoped [`ChannelRouter`] on demand from the DB-backed
/// channel registry.
///
/// Unlike [`build_initial_channel_router_from_store`] (which is a
/// startup-time snapshot across all tenants for the single-bot
/// dispatcher), this helper filters `list_for_supervisor` rows to those
/// belonging to `tenant_ctx` and decrypts their tokens under the same
/// tenant's DEK.  Used by per-request handlers (`send_notification`,
/// `test_channel`) so a channel created via the REST API after server
/// startup is immediately reachable, and so tenant A's notification
/// cannot fan out through tenant B's channels.
///
/// On any DB error we fall back to a CLI-only router rather than
/// surfacing the error — this keeps the M1 "test message" UX usable
/// when the store is transiently unavailable. A caller that must tell a
/// store it could not read from a channel that is not connected (feedback
/// delivery, which records the difference) uses
/// [`load_tenant_channel_router`] instead.
pub async fn build_tenant_channel_router_from_store(
    store: &dyn ChannelStore,
    tenant_ctx: &TenantContext,
) -> Arc<ChannelRouter> {
    match load_tenant_channel_router(store, tenant_ctx).await {
        Ok(loaded) => loaded.router,
        Err(err) => {
            tracing::warn!(
                error = %err,
                "failed to load DB-backed channel registry for tenant; falling back to CLI-only router"
            );
            Arc::new(ChannelRouter::cli_only())
        }
    }
}

/// A tenant's outbound channel router as [`load_tenant_channel_router`]
/// built it, with the connected channels it could not build because the
/// store could not be read at that moment.
pub struct TenantChannelRouter {
    /// The tenant's outbound router: every connected channel whose row was
    /// read and whose transport could be built.
    pub router: Arc<ChannelRouter>,
    /// Channel type → error, for connected channels missing from
    /// [`Self::router`] only because reading their row failed transiently
    /// ([`ah_bot_manager::ChannelStoreError::is_transient`]). Such a channel
    /// is connected but unreadable right now, which is not the same as not
    /// connected: a caller recording an outcome should try again later.
    pub unreadable: HashMap<String, String>,
}

/// [`build_tenant_channel_router_from_store`] without the fallback: an error
/// listing the tenant's channels is returned instead of being turned into a
/// CLI-only router, and a row that could not be read transiently is reported
/// in [`TenantChannelRouter::unreadable`] instead of being skipped silently.
/// A row that can never be read (its token does not decrypt, its org id is
/// malformed) is skipped as before: that channel cannot be used.
pub async fn load_tenant_channel_router(
    store: &dyn ChannelStore,
    tenant_ctx: &TenantContext,
) -> std::result::Result<TenantChannelRouter, ah_bot_manager::ChannelStoreError> {
    let rows = store.list_for_supervisor().await?;
    let mut registry = ChannelRegistry::default();
    let mut unreadable = HashMap::new();
    for row in rows {
        if row.org_id != tenant_ctx.org_id().as_str() {
            continue;
        }
        match supervisor_row_to_registration(store, &row).await {
            Ok(registration) => {
                registry.channels.insert(row.channel_type.clone(), registration);
            }
            Err(err) if err.is_transient() => {
                tracing::warn!(
                    channel_id = %row.id,
                    error = %err,
                    "could not read channel registration for tenant; reporting it unreadable"
                );
                unreadable.insert(row.channel_type.clone(), err.to_string());
            }
            Err(err) => {
                tracing::warn!(
                    channel_id = %row.id,
                    error = %err,
                    "failed to build channel registration for tenant; skipping row"
                );
            }
        }
    }
    // M3: outbound-only router.  Per-request handlers like
    // `send_notification` use this for fan-out only; inbound polling is
    // owned by the supervisor's per-bot worker.
    Ok(TenantChannelRouter {
        router: Arc::new(build_outbound_only_router(&registry)),
        unreadable,
    })
}

async fn supervisor_row_to_registration(
    store: &dyn ChannelStore,
    row: &SupervisorChannelRow,
) -> std::result::Result<ChannelRegistration, ah_bot_manager::ChannelStoreError> {
    let mut config: HashMap<String, String> = row.config.clone();

    // Promote the dedicated columns into the config map so the existing
    // dispatcher and `from_registry` paths see the same shape they used
    // to get from `.ah/channels.toml`.
    if let Some(chat_id) = row.chat_id.as_deref() {
        config.insert("chat_id".to_string(), chat_id.to_string());
    }
    if let Some(agent) = row.agent.as_deref() {
        config.insert("agent".to_string(), agent.to_string());
    }
    if let Some(workspace) = row.workspace_path.as_deref() {
        config.insert("workspace".to_string(), workspace.to_string());
    }
    if let Some(model) = row.model.as_deref() {
        config.insert("model".to_string(), model.to_string());
    }

    // Decrypt the token under this row's tenant DEK.  Builders expect the
    // plaintext under the channel-specific key (`bot_token` for Telegram,
    // `webhook_url` etc.).
    let tenant_ctx = TenantContext::new(TenantId::new(&row.org_id).map_err(|e| {
        ah_bot_manager::BotManagerError::other(format!(
            "invalid org_id in channels row {}: {e}",
            row.id
        ))
    })?);
    // The error keeps its kind (`ChannelStoreError::is_transient` reads it),
    // so a caller can tell an unreachable store from an unreadable secret.
    if let Some(plaintext) = store.reveal_token(&tenant_ctx, &row.id).await? {
        let key = match row.channel_type.as_str() {
            "telegram" => "bot_token",
            "slack" => "bot_token",
            // Email's "token" is the SMTP password; the existing email
            // channel reads it from `smtp_pass`.
            "email" => "smtp_pass",
            _ => "token",
        };
        config.insert(key.to_string(), plaintext);
    }

    Ok(ChannelRegistration {
        channel_type: row.channel_type.clone(),
        config,
        registered_at: chrono::Utc::now().to_rfc3339(),
    })
}

fn spawn_recordings_index_backfill(
    db: Arc<Database>,
    recordings_dir: PathBuf,
) -> tokio::task::JoinHandle<()> {
    // HHP-M6: its acquires are labelled `startup_backfill`.
    tokio::spawn(ah_hub_metrics::in_background(
        ah_hub_metrics::Job::StartupBackfill,
        async move {
            if let Err(err) = backfill_recordings_index_from_events_ahr(&db, &recordings_dir).await
            {
                tracing::warn!(
                    path = %recordings_dir.display(),
                    error = %err,
                    "background recordings_index backfill failed"
                );
            }
        },
    ))
}

const RECORDINGS_INDEX_BACKFILL_YIELD_EVERY: usize = 32;
const RECORDINGS_INDEX_BACKFILL_WARNING_LIMIT: usize = 5;

async fn backfill_recordings_index_from_events_ahr(
    db: &Database,
    recordings_dir: &Path,
) -> Result<usize> {
    maybe_delay_recordings_index_backfill_for_tests(recordings_dir).await;

    let entries = match std::fs::read_dir(recordings_dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(err) => {
            tracing::warn!(
                path = %recordings_dir.display(),
                error = %err,
                "failed to scan recordings directory for recordings_index backfill"
            );
            return Ok(0);
        }
    };

    let store = RecordingsIndexStore::new(db.pool());
    // Each recording is decoded on the blocking pool, one at a time, and the
    // pass rests after each, yielding to the hub's requests
    // (crate::background_pace): run back to back on an async worker over
    // every recording, these decodes held the runtime for minutes after a
    // start (25.2 staging, 2026-11-27).
    let pace = crate::background_pace::Pace::new(Some(db.pool().clone()));
    let mut backfilled = 0usize;
    let mut scanned = 0usize;
    let mut non_regular_candidates = 0usize;
    let mut read_failures = 0usize;
    for entry in entries.flatten() {
        scanned += 1;
        if scanned.is_multiple_of(RECORDINGS_INDEX_BACKFILL_YIELD_EVERY) {
            tokio::task::yield_now().await;
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }

        let Ok(entry_type) = entry.file_type() else {
            continue;
        };
        if !entry_type.is_dir() {
            continue;
        }
        let file_name = entry.file_name();
        let Some(session_id) = file_name.to_str() else {
            continue;
        };
        if !ahr_events::is_safe_session_id_component(session_id) {
            tracing::warn!(
                session_id = %session_id,
                "skipping unsafe session id while backfilling recordings_index"
            );
            continue;
        }

        let events_path = ahr_events::events_ahr_path(recordings_dir, session_id);
        let Ok(metadata) = std::fs::symlink_metadata(&events_path) else {
            continue;
        };
        if !metadata.is_file() {
            non_regular_candidates += 1;
            if non_regular_candidates <= RECORDINGS_INDEX_BACKFILL_WARNING_LIMIT {
                tracing::warn!(
                    path = %events_path.display(),
                    "skipping recordings_index backfill candidate that is not a regular file"
                );
            }
            continue;
        }

        let decode_started = std::time::Instant::now();
        let decoded = {
            let events_path = events_path.clone();
            tokio::task::spawn_blocking(move || {
                ahr_events::visit_session_info_events(&events_path, |_| {})
            })
            .await
            .unwrap_or_else(|error| Err(anyhow::anyhow!("the decode task failed: {error}")))
        };
        pace.rest_after(decode_started.elapsed()).await;
        let event_count = match decoded {
            Ok(0) => continue,
            Ok(count) => count as i64,
            Err(err) => {
                read_failures += 1;
                if read_failures <= RECORDINGS_INDEX_BACKFILL_WARNING_LIMIT {
                    tracing::warn!(
                        session_id = %session_id,
                        path = %events_path.display(),
                        error = %err,
                        "failed to read session-info events.ahr while backfilling recordings_index"
                    );
                } else {
                    tracing::trace!(
                        session_id = %session_id,
                        path = %events_path.display(),
                        error = %err,
                        "failed to read session-info events.ahr while backfilling recordings_index"
                    );
                }
                continue;
            }
        };

        let row =
            store
                .ensure_row(session_id, &events_path.to_string_lossy())
                .await
                .map_err(|err| {
                    anyhow::anyhow!("recordings_index ensure_row for {session_id}: {err}")
                })?;
        let acknowledged_seq = row.acknowledged_seq.max(event_count);
        if acknowledged_seq > row.acknowledged_seq {
            store.bump_acknowledged_seq(session_id, acknowledged_seq).await.map_err(|err| {
                anyhow::anyhow!("recordings_index bump_acknowledged_seq for {session_id}: {err}")
            })?;
        }
        backfilled += 1;
    }

    if non_regular_candidates > RECORDINGS_INDEX_BACKFILL_WARNING_LIMIT {
        tracing::warn!(
            count = non_regular_candidates,
            suppressed = non_regular_candidates - RECORDINGS_INDEX_BACKFILL_WARNING_LIMIT,
            path = %recordings_dir.display(),
            "suppressed recordings_index backfill warnings for non-regular events.ahr candidates"
        );
    }
    if read_failures > RECORDINGS_INDEX_BACKFILL_WARNING_LIMIT {
        tracing::warn!(
            count = read_failures,
            suppressed = read_failures - RECORDINGS_INDEX_BACKFILL_WARNING_LIMIT,
            path = %recordings_dir.display(),
            "suppressed recordings_index backfill warnings for unreadable events.ahr files"
        );
    }
    if backfilled > 0 {
        tracing::info!(
            count = backfilled,
            path = %recordings_dir.display(),
            "backfilled recordings_index rows from local events.ahr files"
        );
    }
    Ok(backfilled)
}

/// Test seam: while `<recordings_dir>/.ah-test-backfill-gate` exists the
/// backfill waits before it scans anything, so a test can hold it for as long
/// as it needs to observe what construction did without it, whatever the load.
#[cfg(test)]
async fn maybe_delay_recordings_index_backfill_for_tests(recordings_dir: &Path) {
    let gate = recordings_dir.join(RECORDINGS_INDEX_BACKFILL_TEST_GATE);
    while gate.exists() {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

#[cfg(test)]
const RECORDINGS_INDEX_BACKFILL_TEST_GATE: &str = ".ah-test-backfill-gate";

#[cfg(not(test))]
async fn maybe_delay_recordings_index_backfill_for_tests(_recordings_dir: &Path) {}

/// Test/internal helper: build the deep-link onboarding primitives.
///
/// Returns a tuple of:
/// 1. `Option<Arc<dyn TelegramApiClient>>` — the platform-bot client.
///    Always `None` in this helper; tests that need a mock wire it
///    explicitly via `Server::with_platform_telegram_client` (or by
///    overwriting the field on `AppState` directly).
/// 2. `Arc<ChatBindingStore>` — the bindings store.
/// 3. `Arc<StartTokenSigner>` — a freshly-generated signer.
/// 4. `Arc<DbJtiSeenSet>` — the persistent seen-set.
///
/// Production paths use [`DefaultServerDependencies::new`] which calls
/// the same helpers but additionally resolves the real platform-bot
/// token from `ServerConfig::platform_bot_token_source`.
///
/// Renamed from `DefaultTelegramM2State` in M6 to reflect the
/// network-agnostic binding store.
pub type DefaultChatOnboardingState = (
    Option<Arc<dyn TelegramApiClient>>,
    Arc<ah_bot_manager::ChatBindingStore>,
    Arc<ah_bot_manager::StartTokenSigner>,
    Arc<ah_bot_manager::DbJtiSeenSet>,
);

/// Backwards-compatible type alias — points at [`DefaultChatOnboardingState`].
/// Use the new name in new code.
pub type DefaultTelegramM2State = DefaultChatOnboardingState;

pub fn build_default_chat_onboarding_state(db: Arc<Database>) -> DefaultChatOnboardingState {
    let bindings = Arc::new(ah_bot_manager::ChatBindingStore::new(db.clone()));
    let signer = Arc::new(
        ah_bot_manager::StartTokenSigner::generate()
            .expect("generate StartTokenSigner — internal RNG should never fail"),
    );
    let seen = Arc::new(ah_bot_manager::DbJtiSeenSet::new(db));
    (None, bindings, signer, seen)
}

/// Backwards-compatible alias for the test helper — delegates to the
/// renamed [`build_default_chat_onboarding_state`].  The M2-era tests
/// imported the old name; the renamed M6 ones use the new one.
pub fn build_default_telegram_m2_state(db: Arc<Database>) -> DefaultChatOnboardingState {
    build_default_chat_onboarding_state(db)
}

/// M7 Slice 1 test helper — construct a fresh
/// [`ah_bot_manager::ChatRoomBindingStore`] backed by `db`.  Tests use
/// this to populate the new `chat_room_bindings` field on `AppState`
/// when they construct one directly rather than going through
/// [`DefaultServerDependencies`].
pub fn build_default_chat_room_binding_store(
    db: Arc<Database>,
) -> Arc<ah_bot_manager::ChatRoomBindingStore> {
    Arc::new(ah_bot_manager::ChatRoomBindingStore::new(db))
}

/// M7 Slice 3 test helper — construct a fresh
/// [`ah_bot_manager::ChatRbacStore`] backed by `db`.  Tests use this to
/// populate the new `chat_rbac_store` field on `AppState` when they
/// construct one directly rather than going through
/// [`DefaultServerDependencies`].
pub fn build_default_chat_rbac_store(db: Arc<Database>) -> Arc<ah_bot_manager::ChatRbacStore> {
    Arc::new(ah_bot_manager::ChatRbacStore::new(db))
}

/// M7 Slice 3 test helper — construct a fresh
/// [`crate::chat_rbac::ChatRbacPolicy`] backed by `db`.  Pairs with
/// [`build_default_chat_rbac_store`] when callers need both.
pub fn build_default_chat_rbac_policy(db: Arc<Database>) -> Arc<crate::chat_rbac::ChatRbacPolicy> {
    Arc::new(crate::chat_rbac::ChatRbacPolicy::new(
        ah_bot_manager::ChatRbacStore::new(db),
    ))
}

/// Resolve the shared platform-bot Telegram API client at server startup.
///
/// When `ServerConfig::platform_bot_token_source` is `Some`, the token is
/// loaded eagerly (so a misconfigured deployment fails at startup, not
/// mid-flight) and wrapped in a [`RealTelegramApiClient`].  When it's
/// `None`, returns `Ok(None)`: tests usually inject a mock via
/// `Server::with_platform_telegram_client` and production deployments
/// without the platform bot just disable the M2 deep-link endpoints.
fn build_platform_telegram_client(
    config: &ServerConfig,
) -> Result<Option<Arc<dyn TelegramApiClient>>> {
    let Some(source) = config.platform_bot_token_source.as_ref() else {
        return Ok(None);
    };
    let token = source.load().map_err(|e| {
        anyhow::anyhow!(
            "failed to load platform-bot token from {:?}: {e}",
            describe_source(source)
        )
    })?;
    Ok(Some(
        Arc::new(RealTelegramApiClient::new(token)) as Arc<dyn TelegramApiClient>
    ))
}

fn describe_source(source: &PlatformTokenSource) -> String {
    match source {
        PlatformTokenSource::EnvVar(name) => format!("env:{name}"),
        PlatformTokenSource::File(path) => format!("file:{}", path.display()),
    }
}

/// Resolve the master KEK at server startup.
///
/// If `ServerConfig::token_encryption_key_path` is `Some`, the file at that
/// path must contain either 32 raw bytes or 64 ASCII hex characters (see
/// [`TokenCipher::load_from_file`]).  If it's `None`, a fresh in-memory
/// random key is generated — fine for tests, but every restart invalidates
/// previously-stored tokens.
fn load_or_generate_token_cipher(config: &ServerConfig) -> Result<TokenCipher> {
    if let Some(path) = config.token_encryption_key_path.as_deref() {
        TokenCipher::load_from_file(path).map_err(|e| {
            anyhow::anyhow!(
                "failed to load token encryption key from {}: {e}",
                path.display()
            )
        })
    } else {
        tracing::warn!(
            "ServerConfig.token_encryption_key_path is unset; generating an ephemeral master key. \
             Tokens stored in the channels table will not survive server restart."
        );
        Ok(TokenCipher::generate())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::branch_maintenance_command_builder::{
        Layer4CommandInvocation, Layer4CommandOutput, Layer4StartingPointCommandRunner,
        install_test_command_runner,
    };
    use crate::starting_point_image_launcher::ProviderNativeImageLaunchRequest;
    use ah_config_types::starting_point::LocalVmImageLauncherConfig;
    use ah_core::WorkingCopyMode;
    use ah_domain_types::starting_point::{ProviderNativeArtifactRef, StartingPointArtifactKind};
    use ah_recorder::{
        format::{EVENT_TAG_SESSION_INFO, EVENT_TAG_TOOL_EXECUTION, RecAgentEvent, Record},
        writer::{AhrWriter, WriterConfig},
    };
    use ah_rest_api_contract::{
        RecordingFinalizeRequest, RuntimeType, SessionEvent, SessionStatus,
    };
    use ah_vm::mock::MockVmOrchestrator;
    use axum::{
        Extension, Json,
        body::Bytes,
        extract::{Path as AxumPath, State},
        http::{HeaderMap, HeaderValue, StatusCode, header::CONTENT_TYPE},
    };
    use std::collections::BTreeMap;
    use std::io::Write as _;
    use std::path::Path;
    use std::sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    };

    /// The executor hands a session's recorder the server's session database
    /// only when it is a file: a SQLite path in any of its spellings, never an
    /// in-memory or PostgreSQL database.
    #[test]
    #[serial_test::parallel(env)]
    fn sqlite_database_file_names_only_a_file() {
        for (path, file) in [
            ("/srv/ah/daemon.sqlite", Some("/srv/ah/daemon.sqlite")),
            (
                "sqlite:/srv/ah/daemon.sqlite",
                Some("/srv/ah/daemon.sqlite"),
            ),
            (
                "sqlite:///srv/ah/daemon.sqlite?mode=rwc",
                Some("/srv/ah/daemon.sqlite"),
            ),
            (":memory:", None),
            ("sqlite::memory:", None),
            ("postgres://worker@db/ah", None),
            ("postgresql://worker@db/ah", None),
            ("", None),
        ] {
            assert_eq!(
                sqlite_database_file(path),
                file.map(std::path::PathBuf::from),
                "{path}"
            );
        }
    }

    struct TestLog {
        path: PathBuf,
        file: std::fs::File,
    }

    impl TestLog {
        fn create(test_name: &str) -> Self {
            let log_dir = PathBuf::from("target")
                .join("test-logs")
                .join("ah-rest-server")
                .join("dependencies");
            std::fs::create_dir_all(&log_dir).expect("create test log directory");
            let path = log_dir.join(format!("{test_name}-{}.log", uuid::Uuid::new_v4()));
            let file = std::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&path)
                .expect("create test log file");
            Self { path, file }
        }

        fn record(&mut self, line: impl AsRef<str>) {
            writeln!(self.file, "{}", line.as_ref()).expect("write test log line");
        }

        fn context(&self) -> String {
            format!(
                "log={} ({} bytes)",
                self.path.display(),
                log_size(&self.path)
            )
        }
    }

    fn log_size(path: &Path) -> u64 {
        std::fs::metadata(path).map(|metadata| metadata.len()).unwrap_or(0)
    }

    #[test]
    #[serial_test::parallel(env)]
    fn real_hosted_background_children_receive_only_worker_database_url() {
        let request_url = "postgresql://request:request-secret@db/app";
        let worker_url = "postgresql://worker:worker-secret@db/app";
        let config = ServerConfig {
            database_path: request_url.to_string(),
            platform: crate::config::PlatformConfig {
                enabled: true,
                worker_database_url: Some(worker_url.to_string()),
                ..Default::default()
            },
            ..Default::default()
        };

        let selected = background_database_path(&config, true)
            .expect("real-hosted background database URL must resolve");
        assert_eq!(selected, worker_url);
        assert_ne!(selected, request_url);
        assert!(shareable_launch_layer4_database_path(selected));
    }

    fn recording_frame(seq: u32, event: &SessionEvent) -> Bytes {
        let record = Record::AgentEvent(RecAgentEvent::new(
            1_700_000_003_000_000_000 + u64::from(seq),
            seq,
            EVENT_TAG_SESSION_INFO,
            serde_json::to_vec(event).expect("serialize recording test event"),
        ));
        let mut encoded = Vec::new();
        record.write_to(&mut encoded).expect("encode recording test record");
        let mut frame = (encoded.len() as u32).to_le_bytes().to_vec();
        frame.extend_from_slice(&encoded);
        Bytes::from(frame)
    }

    fn recording_append_headers(seq: u32) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            CONTENT_TYPE,
            HeaderValue::from_static("application/vnd.ah.ahr-frames"),
        );
        headers.insert("x-ah-frame-count", HeaderValue::from_static("1"));
        headers.insert(
            "x-ah-last-event-seq",
            HeaderValue::from_str(&seq.to_string()).expect("valid recording sequence header"),
        );
        headers
    }

    #[derive(Debug, Default)]
    struct RecordingLayer4CommandRunner {
        calls: Mutex<Vec<Layer4CommandInvocation>>,
    }

    #[async_trait]
    impl Layer4StartingPointCommandRunner for RecordingLayer4CommandRunner {
        async fn run(
            &self,
            invocation: Layer4CommandInvocation,
        ) -> std::result::Result<Layer4CommandOutput, String> {
            self.calls.lock().expect("recording runner calls mutex").push(invocation);
            Ok(Layer4CommandOutput {
                success: true,
                status: "exit status: 0".to_string(),
                stdout: Vec::new(),
                stderr: Vec::new(),
            })
        }
    }

    fn test_default_task_executor(db: Arc<Database>, config: &ServerConfig) -> TaskExecutor {
        let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let branch_maintenance_service =
            crate::state::default_branch_maintenance_service_with_database_path(
                Arc::clone(&db),
                &config.database_path,
            );

        build_default_task_executor(
            db,
            session_store,
            config,
            &config.database_path,
            branch_maintenance_service,
            Default::default(),
        )
    }

    /// The server's own executor is built with the refusal of a deployment
    /// that serves several people, so a resume there (like every start, which
    /// passes the same gate) is refused; with the administrator's setting, and
    /// on a server with one person, it is not.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn the_servers_own_executor_refuses_other_peoples_tasks_without_the_setting()
    -> anyhow::Result<()> {
        let db = Arc::new(Database::open_in_memory().await?);
        let several = ServerConfig {
            database_path: ":memory:".to_string(),
            deployment_mode: crate::config::DeploymentMode::MultiTenant,
            ..Default::default()
        };
        let refused = test_default_task_executor(Arc::clone(&db), &several)
            .reserve_resumed_task("ses-several-people")
            .await
            .err()
            .map(|error| format!("{error:#}"))
            .unwrap_or_default();
        assert!(
            refused.contains(crate::hosted_placement::RUN_TASKS_OF_OTHER_PEOPLE_KEY),
            "a server for several people must refuse and name the setting: {refused:?}"
        );
        let allowed = ServerConfig {
            run_tasks_of_other_people: true,
            ..several
        };
        assert!(
            test_default_task_executor(Arc::clone(&db), &allowed)
                .reserve_resumed_task("ses-several-people")
                .await
                .is_ok(),
            "the administrator allowed it"
        );
        let one = ServerConfig {
            database_path: ":memory:".to_string(),
            ..Default::default()
        };
        assert!(
            test_default_task_executor(db, &one)
                .reserve_resumed_task("ses-one-person")
                .await
                .is_ok(),
            "a server with one person notices nothing"
        );
        Ok(())
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn read_only_dependencies_do_not_start_executor_or_task_controller() -> anyhow::Result<()>
    {
        let config = ServerConfig {
            database_path: ":memory:".to_string(),
            ..Default::default()
        };

        let deps = DefaultServerDependencies::new_read_only(config).await?;
        let (state, abort_handles) = deps.into_state_with_abort_handles();

        assert!(
            state.task_controller.is_none(),
            "read-only dependencies should not expose live task controls"
        );
        assert!(
            abort_handles.is_empty(),
            "read-only dependencies should not start executor background tasks"
        );

        Ok(())
    }
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn read_only_file_backed_dependencies_do_not_start_executor_or_layer4_commands()
    -> anyhow::Result<()> {
        let temp_dir = tempfile::tempdir()?;
        let db_path = temp_dir.path().join("rest.sqlite");
        let runner = Arc::new(RecordingLayer4CommandRunner::default());
        let _runner_guard = install_test_command_runner(runner.clone());
        let config = ServerConfig {
            database_path: db_path.display().to_string(),
            ..Default::default()
        };

        let deps = DefaultServerDependencies::new_read_only(config).await?;
        let (state, abort_handles) = deps.into_state_with_abort_handles();

        assert!(
            state.task_controller.is_none(),
            "read-only dependencies should not expose live task controls"
        );
        assert!(
            abort_handles.is_empty(),
            "read-only dependencies should not start executor background tasks"
        );
        assert!(
            runner.calls.lock().expect("recording runner calls mutex").is_empty(),
            "read-only dependency construction should not invoke launch-time Layer-4 commands"
        );

        Ok(())
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn default_task_executor_omits_launch_layer4_service_for_in_memory_database()
    -> anyhow::Result<()> {
        let config = ServerConfig {
            database_path: ":memory:".to_string(),
            ..Default::default()
        };
        let db = Arc::new(Database::open_in_memory().await?);

        let executor = test_default_task_executor(db, &config);

        assert!(
            !executor.has_launch_layer4_build_service(),
            "in-memory databases cannot be shared with the launch-time child process"
        );
        assert!(
            executor.has_source_only_delta_applier(),
            "production default launch must keep the REST source-only delta applier wired"
        );
        assert!(
            executor.has_provider_native_image_launcher(),
            "production default launch must keep the devcontainer/OCI image launcher wired"
        );

        Ok(())
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn default_task_executor_omits_launch_layer4_service_for_sqlite_memory_url()
    -> anyhow::Result<()> {
        let config = ServerConfig {
            database_path: "sqlite::memory:".to_string(),
            ..Default::default()
        };
        let db = Arc::new(Database::open("sqlite::memory:", &Default::default()).await?);

        let executor = test_default_task_executor(db, &config);

        assert!(
            !executor.has_launch_layer4_build_service(),
            "sqlite::memory: databases cannot be shared with the launch-time child process"
        );
        assert!(
            executor.has_source_only_delta_applier(),
            "production default launch must keep the REST source-only delta applier wired"
        );
        assert!(
            executor.has_provider_native_image_launcher(),
            "production default launch must keep the devcontainer/OCI image launcher wired"
        );

        Ok(())
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn default_task_executor_wires_launch_layer4_service_for_file_backed_database()
    -> anyhow::Result<()> {
        let temp_dir = tempfile::tempdir()?;
        let db_path = temp_dir.path().join("rest.sqlite");
        let database_path = db_path.display().to_string();
        let config = ServerConfig {
            database_path: database_path.clone(),
            ..Default::default()
        };
        let db = Arc::new(
            Database::open(&format!("sqlite:{database_path}"), &Default::default()).await?,
        );

        let executor = test_default_task_executor(db, &config);

        assert!(
            executor.has_launch_layer4_build_service(),
            "file-backed SQLite databases can be shared with the launch-time child process"
        );
        assert!(
            executor.has_source_only_delta_applier(),
            "production default launch must keep the REST source-only delta applier wired"
        );
        assert!(
            executor.has_provider_native_image_launcher(),
            "production default launch must keep the devcontainer/OCI image launcher wired"
        );

        Ok(())
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn default_task_executor_wires_rest_source_only_delta_applier() -> anyhow::Result<()> {
        let config = ServerConfig {
            database_path: ":memory:".to_string(),
            ..Default::default()
        };
        let db = Arc::new(Database::open_in_memory().await?);

        let executor = test_default_task_executor(db, &config);

        assert!(
            executor.has_source_only_delta_applier(),
            "production default launch must wire the REST source-only delta applier"
        );

        Ok(())
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn local_vm_image_launcher_config_disabled_does_not_probe_qemu() -> anyhow::Result<()> {
        let mut log =
            TestLog::create("local_vm_image_launcher_config_disabled_does_not_probe_qemu");
        let factory_called = Arc::new(AtomicBool::new(false));
        let factory_called_clone = Arc::clone(&factory_called);

        let launcher = local_vm_image_launcher_for_config(None, move |_| {
            factory_called_clone.store(true, Ordering::SeqCst);
            Ok(Arc::new(MockVmOrchestrator::new()) as Arc<dyn ah_vm::VmOrchestrator>)
        });

        assert!(
            !factory_called.load(Ordering::SeqCst),
            "missing config must not probe or initialize QEMU; {}",
            log.context()
        );

        let error = launcher
            .launch_image_starting_point(local_vm_launch_request_with_metadata(
                "session-disabled-no-config",
                "local-vm.qcow2",
            ))
            .await
            .expect_err("unconfigured local VM launcher should fail closed");
        let message = format!("{error:#}");
        assert!(
            message.contains("no configured QEMU/KVM local-VM image launcher"),
            "unexpected error: {message}; {}",
            log.context()
        );
        log.record(format!("no_config_error={message}"));

        let disabled = StartingPointConfig {
            local_vm_image_launcher: Some(LocalVmImageLauncherConfig {
                enabled: Some(false),
                qemu_base_dir: Some(PathBuf::from("/tmp/should-not-be-used")),
            }),
            ..Default::default()
        };
        let factory_called = Arc::new(AtomicBool::new(false));
        let factory_called_clone = Arc::clone(&factory_called);
        let launcher = local_vm_image_launcher_for_config(Some(&disabled), move |_| {
            factory_called_clone.store(true, Ordering::SeqCst);
            Ok(Arc::new(MockVmOrchestrator::new()) as Arc<dyn ah_vm::VmOrchestrator>)
        });

        assert!(
            !factory_called.load(Ordering::SeqCst),
            "disabled config must not probe or initialize QEMU; {}",
            log.context()
        );
        let error = launcher
            .launch_image_starting_point(local_vm_launch_request_with_metadata(
                "session-disabled-explicit",
                "local-vm.qcow2",
            ))
            .await
            .expect_err("disabled local VM launcher should fail closed");
        let message = format!("{error:#}");
        assert!(
            message.contains("local-VM image launcher is disabled"),
            "unexpected error: {message}; {}",
            log.context()
        );
        log.record(format!("disabled_error={message}"));

        Ok(())
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn local_vm_image_launcher_config_enabled_launches_and_cleans_mock_qemu()
    -> anyhow::Result<()> {
        let mut log =
            TestLog::create("local_vm_image_launcher_config_enabled_launches_and_cleans_mock_qemu");
        let qemu_base_dir = tempfile::tempdir()?;
        let qemu_base_dir_path = qemu_base_dir.path().join("qemu-state");
        let image_reference = "configured-local-vm.qcow2";
        let config = StartingPointConfig {
            local_vm_image_launcher: Some(LocalVmImageLauncherConfig {
                enabled: Some(true),
                qemu_base_dir: Some(qemu_base_dir_path.clone()),
            }),
            ..Default::default()
        };
        let observed_base_dir = Arc::new(Mutex::new(None::<PathBuf>));
        let observed_base_dir_clone = Arc::clone(&observed_base_dir);
        let orchestrator = Arc::new(MockVmOrchestrator::new().with_image(image_reference));
        let orchestrator_clone = Arc::clone(&orchestrator);

        let launcher = local_vm_image_launcher_for_config(Some(&config), move |base_dir| {
            *observed_base_dir_clone.lock().expect("base dir mutex") =
                base_dir.map(Path::to_path_buf);
            Ok(orchestrator_clone as Arc<dyn ah_vm::VmOrchestrator>)
        });

        assert_eq!(
            *observed_base_dir.lock().expect("base dir mutex"),
            Some(qemu_base_dir_path.clone()),
            "enabled config should pass the configured QEMU base dir to the orchestrator factory"
        );

        let outcome = launcher
            .launch_image_starting_point(local_vm_launch_request_with_metadata(
                "session-configured-qemu",
                image_reference,
            ))
            .await?;
        match outcome.handoff {
            crate::starting_point_image_launcher::ProviderNativeImageLaunchHandoff::RemoteRestAccessPoint {
                target_rest_url,
                target_workspace_identity,
            } => {
                assert_eq!(target_rest_url, "http://127.0.0.1:49160");
                assert_eq!(target_workspace_identity, "/workspace");
            }
            other => panic!("expected remote REST handoff, got {other:?}"),
        }

        assert_eq!(orchestrator.calls_for("create_vm").len(), 1);
        assert_eq!(orchestrator.calls_for("start_vm").len(), 1);
        assert_eq!(orchestrator.vm_count(), 1);

        assert!(
            launcher.cleanup_image_launch("session-configured-qemu").await?,
            "cleanup should release the retained configured local VM launch"
        );
        assert_eq!(orchestrator.vm_count(), 0);
        assert_eq!(orchestrator.calls_for("delete_vm").len(), 1);
        log.record(format!(
            "qemu_base_dir={}\ncreate_calls={:?}\ndelete_calls={:?}",
            qemu_base_dir_path.display(),
            orchestrator.calls_for("create_vm"),
            orchestrator.calls_for("delete_vm")
        ));

        Ok(())
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn default_task_executor_wires_provider_native_image_launcher() -> anyhow::Result<()> {
        let mut log = TestLog::create("default_task_executor_wires_provider_native_image_launcher");
        let config = ServerConfig {
            database_path: ":memory:".to_string(),
            ..Default::default()
        };
        let db = Arc::new(Database::open_in_memory().await?);

        let executor = test_default_task_executor(db, &config);

        assert!(
            executor.has_provider_native_image_launcher(),
            "production default launch must wire routed provider-native image launchers"
        );
        let launcher = executor
            .provider_native_image_launcher_for_testing()
            .expect("default executor should expose provider-native image launcher to tests");

        let error = launcher
            .launch_image_starting_point(ProviderNativeImageLaunchRequest {
                session_id: Some("session-local-vm".to_string()),
                tenant: TenantContext::default(),
                project_id: Some("project-1".to_string()),
                runtime_type: RuntimeType::Local,
                source_workspace_path: PathBuf::from("/workspace/source"),
                working_copy_mode: WorkingCopyMode::Isolated,
                selected_starting_point_id: "sp-local-vm".to_string(),
                selected_artifact_id: "artifact-local-vm".to_string(),
                artifact_kind: StartingPointArtifactKind::LocalVmImage,
                provider_ref: ProviderNativeArtifactRef {
                    provider: "qemu".to_string(),
                    reference: "local-vm.qcow2".to_string(),
                    metadata: BTreeMap::new(),
                },
            })
            .await
            .expect_err("default routed launcher must fail closed for unsupported local VM images");
        let message = format!("{error:#}");
        assert!(
            message.contains("no usable VM orchestrator"),
            "unexpected error: {message}; {}",
            log.context()
        );
        assert!(
            message.contains("no configured QEMU/KVM local-VM image launcher"),
            "unexpected error: {message}; {}",
            log.context()
        );
        assert!(
            !message.contains("targetRestUrl"),
            "missing metadata should now reach the unconfigured launcher guard instead \
             of stale metadata validation: {message}; {}",
            log.context()
        );
        assert!(
            !message.contains("no provider-native image launcher route registered"),
            "default local VM route should be installed, got old no-route error: {message}; {}",
            log.context()
        );
        log.record(format!("local_vm_error={message}"));

        let error = launcher
            .launch_image_starting_point(ProviderNativeImageLaunchRequest {
                session_id: Some("session-local-vm-with-metadata".to_string()),
                tenant: TenantContext::default(),
                project_id: Some("project-1".to_string()),
                runtime_type: RuntimeType::Local,
                source_workspace_path: PathBuf::from("/workspace/source"),
                working_copy_mode: WorkingCopyMode::Isolated,
                selected_starting_point_id: "sp-local-vm".to_string(),
                selected_artifact_id: "artifact-local-vm".to_string(),
                artifact_kind: StartingPointArtifactKind::LocalVmImage,
                provider_ref: ProviderNativeArtifactRef {
                    provider: "qemu".to_string(),
                    reference: "local-vm.qcow2".to_string(),
                    metadata: BTreeMap::from([
                        (
                            crate::local_vm_image_launcher::TARGET_REST_URL_METADATA_KEY
                                .to_string(),
                            "http://127.0.0.1:49160".to_string(),
                        ),
                        (
                            crate::local_vm_image_launcher::TARGET_WORKSPACE_IDENTITY_METADATA_KEY
                                .to_string(),
                            "/workspace".to_string(),
                        ),
                    ]),
                },
            })
            .await
            .expect_err(
                "default local VM route must remain installed but fail unavailable after metadata",
            );
        let message = format!("{error:#}");
        assert!(
            message.contains("no usable VM orchestrator"),
            "unexpected error: {message}; {}",
            log.context()
        );
        assert!(
            message.contains("no configured QEMU/KVM local-VM image launcher"),
            "unexpected error: {message}; {}",
            log.context()
        );
        assert!(
            !message.contains("targetRestUrl"),
            "valid metadata should reach orchestrator-unavailable instead: {message}; {}",
            log.context()
        );
        log.record(format!("local_vm_valid_metadata_error={message}"));

        let error = launcher
            .launch_image_starting_point(ProviderNativeImageLaunchRequest {
                session_id: Some("session-cloud-vm".to_string()),
                tenant: TenantContext::default(),
                project_id: Some("project-1".to_string()),
                runtime_type: RuntimeType::Local,
                source_workspace_path: PathBuf::from("/workspace/source"),
                working_copy_mode: WorkingCopyMode::Isolated,
                selected_starting_point_id: "sp-cloud-vm".to_string(),
                selected_artifact_id: "artifact-cloud-vm".to_string(),
                artifact_kind: StartingPointArtifactKind::CloudVmImage,
                provider_ref: ProviderNativeArtifactRef {
                    provider: "aws-ec2".to_string(),
                    reference: "ami-1234567890abcdef0".to_string(),
                    metadata: BTreeMap::new(),
                },
            })
            .await
            .expect_err("default cloud VM route must fail closed as unavailable");
        let message = format!("{error:#}");
        assert!(
            message.contains("cloud VM provider-native image launcher is unavailable"),
            "unexpected error: {message}; {}",
            log.context()
        );
        assert!(
            message.contains("no configured cloud VM image launcher"),
            "unexpected error: {message}; {}",
            log.context()
        );
        assert!(
            !message.contains("no provider-native image launcher route registered"),
            "default cloud VM route should be installed, got old no-route error: {message}; {}",
            log.context()
        );
        log.record(format!("cloud_vm_error={message}"));

        Ok(())
    }

    fn local_vm_launch_request_with_metadata(
        session_id: &str,
        image_reference: &str,
    ) -> ProviderNativeImageLaunchRequest {
        ProviderNativeImageLaunchRequest {
            session_id: Some(session_id.to_string()),
            tenant: TenantContext::default(),
            project_id: Some("project-1".to_string()),
            runtime_type: RuntimeType::Local,
            source_workspace_path: PathBuf::from("/workspace/source"),
            working_copy_mode: WorkingCopyMode::Isolated,
            selected_starting_point_id: "sp-local-vm".to_string(),
            selected_artifact_id: "artifact-local-vm".to_string(),
            artifact_kind: StartingPointArtifactKind::LocalVmImage,
            provider_ref: ProviderNativeArtifactRef {
                provider: "qemu".to_string(),
                reference: image_reference.to_string(),
                metadata: BTreeMap::from([
                    (
                        crate::local_vm_image_launcher::TARGET_REST_URL_METADATA_KEY.to_string(),
                        "http://127.0.0.1:49160".to_string(),
                    ),
                    (
                        crate::local_vm_image_launcher::TARGET_WORKSPACE_IDENTITY_METADATA_KEY
                            .to_string(),
                        "/workspace".to_string(),
                    ),
                ]),
            },
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn dependency_build_backfills_recordings_index_from_events_ahr() -> anyhow::Result<()> {
        let mut log = TestLog::create("dependency-backfill-terminal-recording-remains-appendable");
        let tmp = tempfile::tempdir()?;
        let recordings_dir = tmp.path().join("recordings");
        let session_id = "backfill-session";
        let events_path = ahr_events::events_ahr_path(&recordings_dir, session_id);
        let mut writer = AhrWriter::create(&events_path, WriterConfig::default())?;
        let mut noisy_payload = vec![b' '; 64 * 1024];
        noisy_payload.push(b'x');
        writer.append_record(Record::AgentEvent(RecAgentEvent::new(
            1_700_000_000_000_000_000,
            1,
            EVENT_TAG_TOOL_EXECUTION,
            noisy_payload,
        )))?;
        writer.append_record(Record::AgentEvent(RecAgentEvent::new(
            1_700_000_001_000_000_000,
            2,
            EVENT_TAG_SESSION_INFO,
            serde_json::to_vec(&SessionEvent::status(SessionStatus::Running, 1))?,
        )))?;
        writer.append_record(Record::AgentEvent(RecAgentEvent::new(
            1_700_000_002_000_000_000,
            3,
            EVENT_TAG_SESSION_INFO,
            serde_json::to_vec(&SessionEvent::status(SessionStatus::Completed, 2))?,
        )))?;
        writer.finalize()?;

        let config = ServerConfig {
            database_path: tmp.path().join("daemon.sqlite").to_string_lossy().to_string(),
            recordings_dir: Some(recordings_dir.clone()),
            ..Default::default()
        };

        let deps = DefaultServerDependencies::new_read_only(config).await?;
        let (state, _) = deps.into_state_with_abort_handles();
        let store = RecordingsIndexStore::new(state.db.pool());
        let row = store
            .get(session_id)
            .await?
            .expect("recordings_index row should be backfilled from local events.ahr");

        assert_eq!(
            row.events_ahr_path.as_str(),
            ahr_events::events_ahr_path(&recordings_dir, session_id)
                .to_string_lossy()
                .as_ref()
        );
        assert_eq!(row.acknowledged_seq, 3);
        assert!(
            !row.finalized,
            "backfill must not infer an upload seal from terminal session status"
        );
        assert_eq!(row.final_event_seq, None);
        assert_eq!(row.finalized_at, None);
        log.record(format!("backfilled_row={row:?}"));

        ah_local_db::test_insert_minimal_session_row(
            state.db.pool(),
            session_id,
            ah_local_db::DEFAULT_TENANT_ID,
        )
        .await?;
        let tenant = TenantContext::default();
        let running = SessionEvent::status(SessionStatus::Running, 3);
        let append = crate::handlers::recording::append_recording(
            Extension(tenant.clone()),
            State(state.clone()),
            AxumPath(session_id.to_string()),
            None,
            recording_append_headers(4),
            recording_frame(4, &running),
        )
        .await
        .map_err(|response| {
            anyhow::anyhow!(
                "recording append after terminal backfill returned {}; {}",
                response.status(),
                log.context()
            )
        })?;
        assert_eq!(append.0.acknowledged_seq, 4);

        let finalized = crate::handlers::recording::finalize_recording(
            Extension(tenant.clone()),
            State(state.clone()),
            AxumPath(session_id.to_string()),
            None,
            axum::http::HeaderMap::new(),
            Json(RecordingFinalizeRequest { final_event_seq: 4 }),
        )
        .await
        .map_err(|response| {
            anyhow::anyhow!(
                "explicit recording finalize returned {}; {}",
                response.status(),
                log.context()
            )
        })?;
        assert!(
            !finalized.0.finalized_at.is_empty(),
            "explicit finalize should return its sealing timestamp; {}",
            log.context()
        );

        let rejected = crate::handlers::recording::append_recording(
            Extension(tenant),
            State(state),
            AxumPath(session_id.to_string()),
            None,
            recording_append_headers(5),
            recording_frame(5, &SessionEvent::status(SessionStatus::Running, 4)),
        )
        .await;
        let response = match rejected {
            Ok(_) => anyhow::bail!(
                "recording append succeeded after explicit finalize; {}",
                log.context()
            ),
            Err(response) => response,
        };
        assert_eq!(response.status(), StatusCode::CONFLICT, "{}", log.context());

        Ok(())
    }

    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn recordings_index_backfill_rejects_symlinked_candidates() -> anyhow::Result<()> {
        use std::os::unix::fs::symlink;

        let mut log = TestLog::create("recordings-index-backfill-rejects-symlink-candidates");
        let tmp = tempfile::tempdir()?;
        let recordings_dir = tmp.path().join("recordings");
        let external_dir = tmp.path().join("external");
        let external_session_id = "external-session";
        let external_events = ahr_events::events_ahr_path(&external_dir, external_session_id);
        let mut writer = AhrWriter::create(&external_events, WriterConfig::default())?;
        writer.append_record(Record::AgentEvent(RecAgentEvent::new(
            1_700_000_000_000_000_000,
            1,
            EVENT_TAG_SESSION_INFO,
            serde_json::to_vec(&SessionEvent::status(SessionStatus::Running, 1))?,
        )))?;
        writer.finalize()?;

        std::fs::create_dir_all(&recordings_dir)?;
        let symlinked_dir_id = "symlinked-session-dir";
        symlink(
            external_dir.join(external_session_id),
            recordings_dir.join(symlinked_dir_id),
        )?;
        let symlinked_file_id = "symlinked-events-file";
        let symlinked_file_dir = recordings_dir.join(symlinked_file_id);
        std::fs::create_dir_all(&symlinked_file_dir)?;
        symlink(&external_events, symlinked_file_dir.join("events.ahr"))?;

        let database_path = tmp.path().join("daemon.sqlite");
        let db = Database::open(
            &format!("sqlite:{}", database_path.display()),
            &Default::default(),
        )
        .await?;
        let backfilled = backfill_recordings_index_from_events_ahr(&db, &recordings_dir).await?;
        log.record(format!("backfilled={backfilled}"));
        assert_eq!(
            backfilled,
            0,
            "backfill must not follow symlinked session directories or events files; {}",
            log.context()
        );

        let store = RecordingsIndexStore::new(db.pool());
        assert_eq!(
            store.get(symlinked_dir_id).await?,
            None,
            "{}",
            log.context()
        );
        assert_eq!(
            store.get(symlinked_file_id).await?,
            None,
            "{}",
            log.context()
        );
        db.close().await;
        Ok(())
    }

    /// 25.2 staging (2026-11-27): the recordings-index backfill decoded every
    /// recording on an async worker, back to back, so the hub's requests
    /// starved for minutes after a start. It now decodes them on the blocking
    /// pool, one at a time, paced (crate::background_pace). On a runtime of one
    /// worker, a probe that sleeps 5 ms in a loop is never late by a third of
    /// one recording's decode while the backfill decodes 8 large recordings
    /// (decoded on the async worker, each holds the one worker that long), and
    /// every one of them gets its index row.
    #[test]
    #[serial_test::parallel(env)]
    fn recordings_index_backfill_decodes_off_the_async_worker() -> anyhow::Result<()> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()?;
        runtime.block_on(async {
            let tmp = tempfile::tempdir()?;
            let recordings_dir = tmp.path().join("recordings");
            let mut state = 0x9E37_79B9_7F4A_7C15_u64;
            let mut noise = |len: usize| -> String {
                (0..len)
                    .map(|_| {
                        state ^= state << 13;
                        state ^= state >> 7;
                        state ^= state << 17;
                        char::from(b'a' + (state % 26) as u8)
                    })
                    .collect()
            };
            let sessions: Vec<String> = (0..8).map(|n| format!("backfilled-{n}")).collect();
            for session_id in &sessions {
                let events_path = ahr_events::events_ahr_path(&recordings_dir, session_id);
                let mut writer = AhrWriter::create(&events_path, WriterConfig::default())?;
                writer.append_record(Record::AgentEvent(RecAgentEvent::new(
                    1_700_000_000_000_000_000,
                    1,
                    EVENT_TAG_SESSION_INFO,
                    serde_json::to_vec(&SessionEvent::status(SessionStatus::Running, 1))?,
                )))?;
                for n in 0..1000_u32 {
                    writer.append_record(Record::AgentEvent(RecAgentEvent::new(
                        1_700_000_000_000_000_000 + u64::from(n),
                        n + 2,
                        EVENT_TAG_SESSION_INFO,
                        serde_json::to_vec(&SessionEvent::log(
                            ah_rest_api_contract::SessionLogLevel::Info,
                            noise(8 * 1024),
                            None,
                            u64::from(n),
                        ))?,
                    )))?;
                }
                writer.finalize()?;
            }
            let database_path = tmp.path().join("daemon.sqlite");
            let db = Database::open(
                &format!("sqlite:{}", database_path.display()),
                &Default::default(),
            )
            .await?;
            // What one recording's decode costs here: the bound below is in
            // proportion to it, and it must be large enough to tell a held
            // worker from scheduling noise.
            let decode = {
                let events = ahr_events::events_ahr_path(&recordings_dir, &sessions[0]);
                tokio::task::spawn_blocking(move || {
                    let started = std::time::Instant::now();
                    ahr_events::visit_session_info_events(&events, |_| {}).expect("decode");
                    started.elapsed()
                })
                .await?
            };
            assert!(
                decode >= std::time::Duration::from_millis(60),
                "premise: a recording decodes in {decode:?}, too fast to tell a held worker"
            );

            let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let probe = tokio::spawn({
                let stop = Arc::clone(&stop);
                async move {
                    let mut worst = std::time::Duration::ZERO;
                    while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                        let asked = std::time::Instant::now();
                        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                        worst = worst.max(
                            asked.elapsed().saturating_sub(std::time::Duration::from_millis(5)),
                        );
                    }
                    worst
                }
            });
            // On the runtime's one worker, beside the probe: `block_on` runs
            // its own future on the test's thread, which no probe shares.
            let backfilled = tokio::spawn({
                let (db, recordings_dir) = (db.clone(), recordings_dir.clone());
                async move { backfill_recordings_index_from_events_ahr(&db, &recordings_dir).await }
            })
            .await??;
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
            let worst = probe.await?;
            assert_eq!(backfilled, sessions.len(), "every recording is indexed");
            assert!(
                worst < decode / 3,
                "an async worker was held {worst:?} while the backfill decoded the recordings \
                 (one decode takes {decode:?})"
            );
            let store = RecordingsIndexStore::new(db.pool());
            for session_id in &sessions {
                assert!(store.get(session_id).await?.is_some(), "{session_id}'s row");
            }
            db.close().await;
            Ok(())
        })
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn production_dependency_build_spawns_recordings_index_backfill() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let recordings_dir = tmp.path().join("recordings");
        let session_id = "background-backfill-session";
        let events_path = ahr_events::events_ahr_path(&recordings_dir, session_id);
        let mut writer = AhrWriter::create(&events_path, WriterConfig::default())?;
        writer.append_record(Record::AgentEvent(RecAgentEvent::new(
            1_700_000_000_000_000_000,
            1,
            EVENT_TAG_SESSION_INFO,
            serde_json::to_vec(&SessionEvent::status(SessionStatus::Completed, 1))?,
        )))?;
        writer.finalize()?;
        // Hold the backfill until construction has returned. Construction
        // that waited for it would never return, so the bound below only has
        // to exceed how long construction takes under a loaded full suite
        // (migrations of a fresh database) -- not race a fixed backfill delay,
        // which it lost on a loaded Linux host.
        let gate = recordings_dir.join(RECORDINGS_INDEX_BACKFILL_TEST_GATE);
        std::fs::write(&gate, b"")?;

        let config = ServerConfig {
            database_path: tmp.path().join("daemon.sqlite").to_string_lossy().to_string(),
            recordings_dir: Some(recordings_dir.clone()),
            ..Default::default()
        };

        let deps = tokio::time::timeout(
            std::time::Duration::from_secs(120),
            DefaultServerDependencies::new(config),
        )
        .await
        .expect("production dependency construction must not wait for recordings_index backfill")?;
        let (state, abort_handles) = deps.into_state_with_abort_handles();
        let store = RecordingsIndexStore::new(state.db.pool());
        assert!(
            store.get(session_id).await?.is_none_or(|row| row.acknowledged_seq == 0),
            "construction returned before the held backfill indexed anything"
        );
        std::fs::remove_file(&gate)?;

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(25);
        let row = loop {
            if let Some(row) = store.get(session_id).await? {
                if row.acknowledged_seq == 1 {
                    break row;
                }
            }
            assert!(
                std::time::Instant::now() < deadline,
                "background recordings_index backfill did not index the historical event before deadline"
            );
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        };

        for handle in abort_handles {
            handle.abort();
        }
        assert_eq!(row.acknowledged_seq, 1);
        assert!(
            !row.finalized,
            "background backfill must leave terminal historical recordings appendable"
        );
        assert_eq!(row.final_event_seq, None);
        assert_eq!(row.finalized_at, None);

        Ok(())
    }
}

/// `notification_store_sqlite_url`: which SQLite file the notification store
/// opens, and the refusal of the single-owner PostgreSQL mode without its
/// per-host file. Pure functions of a `ServerConfig`: no mock, no database.
#[cfg(test)]
mod notification_store_url_tests {
    use super::*;

    fn config(database_path: &str, single_owner_postgres: bool) -> ServerConfig {
        ServerConfig {
            database_path: database_path.to_string(),
            single_owner_postgres,
            ..ServerConfig::default()
        }
    }

    #[test]
    fn test_sqlite_server_opens_its_own_database_file() {
        let url = notification_store_sqlite_url(&config("/var/ah/state.db", false), None).unwrap();
        assert_eq!(url.as_deref(), Some("sqlite:/var/ah/state.db"));
        let url = notification_store_sqlite_url(&config("sqlite:/x.db", false), None).unwrap();
        assert_eq!(url.as_deref(), Some("sqlite:/x.db"));
    }

    #[test]
    fn test_in_memory_and_plain_postgres_servers_wire_no_notification_store() {
        for path in [":memory:", "postgres://u@h/db", "postgresql://u@h/db"] {
            let url = notification_store_sqlite_url(&config(path, false), None).unwrap();
            assert_eq!(url, None, "{path}");
        }
    }

    #[test]
    fn test_single_owner_postgres_uses_the_per_host_file_not_the_hub_url() {
        let config = config("postgres://u@h/db", true);
        let url =
            notification_store_sqlite_url(&config, Some("/home/u/.local/ah/lease.db")).unwrap();
        assert_eq!(url.as_deref(), Some("sqlite:/home/u/.local/ah/lease.db"));
        let url = notification_store_sqlite_url(&config, Some("sqlite:/y.db")).unwrap();
        assert_eq!(url.as_deref(), Some("sqlite:/y.db"));
    }

    #[test]
    fn test_single_owner_postgres_without_a_per_host_file_is_refused() {
        let err = notification_store_sqlite_url(&config("postgres://u@h/db", true), None)
            .expect_err("a 503 for a store the operator asked for would hide the omission");
        assert!(
            err.to_string().contains("per-host database path"),
            "the refusal names what is missing: {err}"
        );
    }
}

/// The Web Push provider configured through the environment
/// (Notification-Routing A.10c): `AH_NOTIFICATION_VAPID_PRIVATE_KEY` (the
/// base64url P-256 private scalar, a server secret) and
/// `AH_NOTIFICATION_VAPID_SUBJECT`. `None`, with the reason logged, when
/// either is missing or the key is malformed.
fn webpush_provider_from_env() -> Option<std::sync::Arc<ah_notification_routing::WebPushProvider>> {
    let key = ah_proc_contain::server_secrets::var("AH_NOTIFICATION_VAPID_PRIVATE_KEY").ok()?;
    let Ok(subject) = std::env::var("AH_NOTIFICATION_VAPID_SUBJECT") else {
        tracing::warn!(
            "AH_NOTIFICATION_VAPID_PRIVATE_KEY is set but AH_NOTIFICATION_VAPID_SUBJECT is not; \
             Web Push stays off (push services require a VAPID subject, RFC 8292 section 2.1)"
        );
        return None;
    };
    let vapid = match ah_notification_routing::webpush_crypto::VapidKey::from_private_b64(&key) {
        Ok(vapid) => vapid,
        Err(err) => {
            tracing::warn!(error = %err, "the VAPID private key is malformed; Web Push stays off");
            return None;
        }
    };
    match ah_notification_routing::WebPushProvider::new(vapid, subject) {
        Ok(provider) => Some(std::sync::Arc::new(provider)),
        Err(err) => {
            tracing::warn!(error = %err, "cannot build the Web Push provider; Web Push stays off");
            None
        }
    }
}
