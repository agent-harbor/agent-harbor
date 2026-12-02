// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The delta rule of every table the hub's SQLite database or its PostgreSQL
//! schema has (plan `milestones/2026-12-01-Hub-HA-On-PostgreSQL.milestones.org`,
//! FHA-M5, "The copy tool").
//!
//! The list is explicit on purpose. The tool reads both schemas at run time and
//! refuses, before it copies anything, when a table of either side has no rule
//! here, or when a rule names a table neither side has
//! ([`super::MigrateError::MissingRules`], [`super::MigrateError::StaleRules`]):
//! a table a later migration adds or drops (FHA-M2, M3, M4) must be decided
//! here, by a person, not defaulted.
//!
//! What each rule means is documented on [`TableRule`]. Whatever the rule, a
//! row deleted at the source is deleted at the target: every rule ends with a
//! primary-key reconciliation, a merge of both sides' keys in the same order.
//!
//! `Full` is the default for every table both sides have: a row-by-row
//! comparison by content hash, which needs no knowledge of how the table is
//! written. A large table moves to [`TableRule::AppendOnly`] or
//! [`TableRule::UpdatedAt`] only with the evidence written beside it (that
//! every write bumps the column, or that rows are never updated), because a
//! wrong cheaper rule loses changes silently.

/// How a table is copied and kept in step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableRule {
    /// Compare every row by its content hash, keyed by the primary key; copy
    /// the rows that differ or are missing, and delete the rows the source no
    /// longer has. Always correct; reads the whole table on both sides.
    Full,
    /// Rows are only ever inserted, with a key that grows (`key`, an integer
    /// column of the primary key). A delta copies the rows above the target's
    /// largest key. Deletes (retention) reach the target by the primary-key
    /// reconciliation.
    AppendOnly {
        /// The growing integer key.
        key: &'static str,
    },
    /// Every insert and update sets `column` (a timestamp) to the time of the
    /// write. A delta copies the rows whose `column` is at or after the
    /// watermark; deletes reach the target by the primary-key reconciliation.
    UpdatedAt {
        /// The timestamp column every write sets.
        column: &'static str,
    },
    /// The table has no primary key: when the two sides' row multisets differ,
    /// the target's rows are all replaced by the source's. For small tables
    /// only.
    ReplaceWhole,
    /// The table exists only in the SQLite schema, and whether the PostgreSQL
    /// mode needs its data is not decided. The tool refuses when it holds
    /// rows, unless the operator names it with `--accept-unmigrated`, which
    /// leaves those rows behind knowingly.
    Unclassified {
        /// What is known: where the server reaches it, and who decides.
        note: &'static str,
    },
    /// The table exists only in the SQLite schema, and the PostgreSQL-mode
    /// server never reaches it, so its rows are not migrated (`because` cites
    /// the code). Its rows are still counted, and the tool refuses a non-empty
    /// one unless the operator names it with `--accept-unmigrated`: no data is
    /// left behind silently.
    NotMigrated {
        /// Why the PostgreSQL-mode server does not need it, with the code cited.
        because: &'static str,
    },
    /// The table exists only in the PostgreSQL schema and another step fills
    /// it; the tool does not copy it, and reports its row count after the copy.
    TargetOnly {
        /// The step that fills it.
        filled_by: &'static str,
    },
}

/// A column one schema has and the other does not, with what happens to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColumnRule {
    /// The table, or `"*"` for every table that has the column.
    pub table: &'static str,
    /// The column.
    pub column: &'static str,
    /// What happens to it, and why.
    pub kind: ColumnRuleKind,
}

/// See [`ColumnRule`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColumnRuleKind {
    /// SQLite only, and deliberately absent from PostgreSQL: not copied; on
    /// `--reverse`, a row the tool inserts into SQLite gets NULL.
    SqliteOnlyDropped {
        /// Why the column has no PostgreSQL counterpart.
        reason: &'static str,
    },
}

/// SQLite columns PostgreSQL deliberately does not have. A column only
/// PostgreSQL has needs no entry when the catalog says what it is: generated
/// (`GENERATED ALWAYS AS ... STORED`), or kept equal to a copied column by a
/// CHECK or a trigger (a mirror the tool writes with its source's value); any
/// other is refused as unclassified.
pub const COLUMN_RULES: &[ColumnRule] = &[ColumnRule {
    table: "drafts",
    column: "repository_id",
    kind: ColumnRuleKind::SqliteOnlyDropped {
        reason: "SQLite only since schema v11 (ah-local-db/src/models.rs:4671); it points \
                     into repository_catalog, which PostgreSQL does not have (hub-ha, 2026-12-01)",
    },
}];

/// The rule of every table (see the module documentation).
pub const TABLE_RULES: &[(&str, TableRule)] = &[
    ("account_credential_facts", TableRule::Full),
    ("account_limit_collector_state", TableRule::Full),
    ("account_limit_device_rosters", TableRule::Full),
    ("account_limit_device_status", TableRule::Full),
    ("account_limit_latest_bindings", TableRule::Full),
    ("account_limit_observations", TableRule::Full),
    ("account_limit_sync_cursors", TableRule::Full),
    ("account_limit_sync_devices", TableRule::Full),
    ("account_limit_windows", TableRule::Full),
    ("account_standings", TableRule::Full),
    ("agents", TableRule::Full),
    ("analytics_counters", TableRule::ReplaceWhole),
    ("analytics_samples", TableRule::ReplaceWhole),
    ("api_keys", TableRule::Full),
    ("audit_events", TableRule::Full),
    ("badge_attributed_commits", TableRule::Full),
    ("badge_attributed_prs", TableRule::Full),
    ("badge_user_rollups", TableRule::Full),
    ("binding_budgets", TableRule::Full),
    ("bootstrap_pickups", TableRule::Full),
    (
        "branch_catalog",
        TableRule::NotMigrated {
            because: "reached only through RepositoryRegistry (ah-local-db/src/models.rs:13047), whose only constructor, LocalRepositoriesEnumerator (ah-core/src/local_repositories_enumerator.rs:181-252), nothing in the server or daemon builds (hub-ha ruling, 2026-12-01)",
        },
    ),
    ("branch_workspaces", TableRule::Full),
    ("cache_gap_samples", TableRule::Full),
    ("channel_messages", TableRule::Full),
    ("channel_secrets", TableRule::Full),
    ("channels", TableRule::Full),
    ("chat_accounts", TableRule::Full),
    ("chat_backfill_cursors", TableRule::Full),
    ("chat_blind_index", TableRule::Full),
    ("chat_history_meta", TableRule::Full),
    ("chat_org_installs", TableRule::Full),
    (
        "chat_project_bindings",
        TableRule::Unclassified {
            note: "read and written in PostgreSQL mode through the server's main database, which has no such table: a defect: its fix is the feature owner's and a cutover prerequisite (FHA-M4; plan commit 346699e25af). Give it a delta rule when PostgreSQL gets the table",
        },
    ),
    ("chat_rbac_mappings", TableRule::Full),
    ("chat_room_bindings", TableRule::Full),
    ("chat_session_aliases", TableRule::Full),
    ("chat_sessions", TableRule::Full),
    ("chat_sync_account_throttle", TableRule::Full),
    ("chat_sync_accounts", TableRule::Full),
    ("chat_sync_conversations", TableRule::Full),
    ("chat_sync_listings", TableRule::Full),
    ("chat_user_bindings", TableRule::Full),
    (
        "chat_webhook_deliveries",
        TableRule::Unclassified {
            note: "read and written in PostgreSQL mode through the server's main database, which has no such table: a defect: its fix is the feature owner's and a cutover prerequisite (FHA-M4; plan commit 346699e25af). Give it a delta rule when PostgreSQL gets the table",
        },
    ),
    ("cloud_account_records", TableRule::Full),
    ("cloud_event_sink_checkpoints", TableRule::Full),
    ("cloud_image_intents", TableRule::Full),
    ("cloud_launches", TableRule::Full),
    ("cloud_session_events", TableRule::Full),
    ("cloud_session_watch", TableRule::Full),
    ("cloud_sessions", TableRule::Full),
    ("commands", TableRule::Full),
    ("config_files", TableRule::Full),
    ("config_fragments", TableRule::Full),
    ("connector_proposal_effects", TableRule::Full),
    ("connector_proposals", TableRule::Full),
    ("conversation_dispatches", TableRule::Full),
    (
        "conversations",
        TableRule::TargetOnly {
            filled_by: "the chat-history import (FHA-M3)",
        },
    ),
    ("credential_pool_claims", TableRule::Full),
    (
        "delegated_agent_audit_log",
        TableRule::Unclassified {
            note: "read and written in PostgreSQL mode through the server's main database, which has no such table: a defect: its fix is the feature owner's and a cutover prerequisite (FHA-M4; plan commit 346699e25af). Give it a delta rule when PostgreSQL gets the table",
        },
    ),
    (
        "delegated_agent_cost_ledger",
        TableRule::Unclassified {
            note: "read and written in PostgreSQL mode through the server's main database, which has no such table: a defect: its fix is the feature owner's and a cutover prerequisite (FHA-M4; plan commit 346699e25af). Give it a delta rule when PostgreSQL gets the table",
        },
    ),
    (
        "delegated_agent_outbound_counters",
        TableRule::Unclassified {
            note: "read and written in PostgreSQL mode through the server's main database, which has no such table: a defect: its fix is the feature owner's and a cutover prerequisite (FHA-M4; plan commit 346699e25af). Give it a delta rule when PostgreSQL gets the table",
        },
    ),
    (
        "delegated_agent_pending_drafts",
        TableRule::Unclassified {
            note: "read and written in PostgreSQL mode through the server's main database, which has no such table: a defect: its fix is the feature owner's and a cutover prerequisite (FHA-M4; plan commit 346699e25af). Give it a delta rule when PostgreSQL gets the table",
        },
    ),
    (
        "delegated_agent_sessions",
        TableRule::Unclassified {
            note: "read and written in PostgreSQL mode through the server's main database, which has no such table: a defect: its fix is the feature owner's and a cutover prerequisite (FHA-M4; plan commit 346699e25af). Give it a delta rule when PostgreSQL gets the table",
        },
    ),
    (
        "delegated_agent_workspace_templates",
        TableRule::Unclassified {
            note: "read and written in PostgreSQL mode through the server's main database, which has no such table: a defect: its fix is the feature owner's and a cutover prerequisite (FHA-M4; plan commit 346699e25af). Give it a delta rule when PostgreSQL gets the table",
        },
    ),
    (
        "delegated_agents",
        TableRule::Unclassified {
            note: "read and written in PostgreSQL mode through the server's main database, which has no such table: a defect: its fix is the feature owner's and a cutover prerequisite (FHA-M4; plan commit 346699e25af). Give it a delta rule when PostgreSQL gets the table",
        },
    ),
    ("device_authorizations", TableRule::Full),
    ("direct_session_deletions", TableRule::Full),
    ("direct_sessions", TableRule::Full),
    ("drafts", TableRule::Full),
    ("email_agent_messages", TableRule::Full),
    ("email_outbound_messages", TableRule::Full),
    ("email_suppressions", TableRule::Full),
    ("email_thread_replies", TableRule::Full),
    ("email_threads", TableRule::Full),
    ("enrollment_jtis", TableRule::Full),
    ("event_append_acks", TableRule::Full),
    ("event_append_log", TableRule::Full),
    ("events", TableRule::Full),
    ("execution_contracts", TableRule::Full),
    ("execution_profile_binding_revisions", TableRule::Full),
    ("execution_profile_bindings", TableRule::Full),
    ("execution_profile_revisions", TableRule::Full),
    ("executor_accepted_epochs", TableRule::Full),
    ("executor_command_journal", TableRule::Full),
    ("executor_credential_grants", TableRule::Full),
    ("executor_features", TableRule::Full),
    ("executor_gateways", TableRule::Full),
    ("executor_session_assignments", TableRule::Full),
    ("executor_team_authorizations", TableRule::Full),
    ("extension_owner_grants", TableRule::Full),
    ("feedback_requests", TableRule::Full),
    ("fs_snapshots", TableRule::Full),
    (
        "history_index_segments",
        TableRule::TargetOnly {
            filled_by: "the chat-history import (FHA-M3)",
        },
    ),
    (
        "history_index_words",
        TableRule::TargetOnly {
            filled_by: "the chat-history import (FHA-M3)",
        },
    ),
    (
        "history_sync_cursors",
        TableRule::TargetOnly {
            filled_by: "the chat-history import (FHA-M3)",
        },
    ),
    ("hook_consents", TableRule::Full),
    ("hosted_executor_assignments", TableRule::Full),
    ("image_gc_reconciliation_runs", TableRule::Full),
    ("imported_sessions", TableRule::Full),
    ("inbound_email_nonces", TableRule::Full),
    ("inbound_login_addresses", TableRule::Full),
    ("inbound_login_arrivals", TableRule::Full),
    ("inbound_login_mailbox_owners", TableRule::Full),
    ("inbound_login_requests", TableRule::Full),
    ("instance_leases", TableRule::Full),
    ("issued_svids", TableRule::Full),
    ("kv", TableRule::Full),
    ("llm_proxy_registrations", TableRule::Full),
    ("llm_proxy_revoked_devices", TableRule::Full),
    ("llm_proxy_tokens", TableRule::Full),
    ("llm_proxy_usage_bindings", TableRule::Full),
    ("login_requests", TableRule::Full),
    ("manager_item_evaluations", TableRule::Full),
    ("operations", TableRule::Full),
    ("org_cell_route_cache", TableRule::Full),
    ("org_cell_route_history", TableRule::Full),
    ("org_cell_routes", TableRule::Full),
    ("org_executor_policies", TableRule::Full),
    ("org_telemetry_badge_settings", TableRule::Full),
    ("orgs", TableRule::Full),
    ("person_passkeys", TableRule::Full),
    ("pkce_authorizations", TableRule::Full),
    ("policy_decision_log", TableRule::Full),
    ("recording_summaries", TableRule::Full),
    ("recordings_index", TableRule::Full),
    (
        "refresh_tokens",
        TableRule::NotMigrated {
            because: "no runtime code queries it; only migration tests do (ah-local-db/src/lib.rs:2416-2470) (hub-ha ruling, 2026-12-01)",
        },
    ),
    ("repos", TableRule::Full),
    (
        "repository_catalog",
        TableRule::NotMigrated {
            because: "the server's only reader skips it on PostgreSQL (ah-local-db/src/repository_fetcher.rs:1273-1289); its other users are client-side (ah-core/src/db/manager.rs:236, ah-cli/src/tui.rs) (hub-ha ruling, 2026-12-01)",
        },
    ),
    ("repository_checkout_remotes", TableRule::Full),
    ("repository_fetcher_interests", TableRule::Full),
    ("repository_fetcher_keeps", TableRule::Full),
    (
        "repository_metadata",
        TableRule::NotMigrated {
            because: "reached only through RepositoryRegistry (ah-local-db/src/models.rs:12822-12903), whose only constructor, LocalRepositoriesEnumerator (ah-core/src/local_repositories_enumerator.rs:181-252), nothing in the server or daemon builds (hub-ha ruling, 2026-12-01)",
        },
    ),
    ("repository_remote_branches", TableRule::Full),
    ("repository_remotes", TableRule::Full),
    ("resource_branches", TableRule::Full),
    ("resource_intents", TableRule::Full),
    ("runtimes", TableRule::Full),
    ("salvage_window_extensions", TableRule::Full),
    ("scheduled_task_run_extras", TableRule::Full),
    ("scheduled_task_runs", TableRule::Full),
    ("scheduled_tasks", TableRule::Full),
    ("scheduled_tasks_wakeup_signals", TableRule::Full),
    ("server_nodes", TableRule::Full),
    ("session_continuation_operations", TableRule::Full),
    ("session_delivery_operations", TableRule::Full),
    ("session_event_cursors", TableRule::Full),
    ("session_events", TableRule::Full),
    ("session_execution_epochs", TableRule::Full),
    ("session_handles", TableRule::Full),
    ("session_obligations", TableRule::Full),
    ("session_prompt_snapshots", TableRule::Full),
    ("session_recovery_attempts", TableRule::Full),
    ("session_responsibilities", TableRule::Full),
    ("session_suggestions", TableRule::Full),
    ("session_wait_state", TableRule::Full),
    ("session_workspace_cleanups", TableRule::Full),
    ("sessions", TableRule::Full),
    ("shards", TableRule::Full),
    ("share_grants", TableRule::Full),
    ("spend_budget_overrides", TableRule::Full),
    ("spend_ledger_entries", TableRule::Full),
    ("spend_window_rollups", TableRule::Full),
    ("start_token_uses", TableRule::Full),
    ("starting_points", TableRule::Full),
    ("support_tickets", TableRule::Full),
    ("task_launch_params", TableRule::Full),
    ("task_operations", TableRule::Full),
    ("task_wait_events", TableRule::Full),
    ("tasks", TableRule::Full),
    ("team_members", TableRule::Full),
    ("teams", TableRule::Full),
    ("tenant_data_keys", TableRule::Full),
    ("unknown_resource_quarantine", TableRule::Full),
    ("user_telemetry_badge_configs", TableRule::Full),
    ("user_vault_devices", TableRule::Full),
    ("user_vault_objects", TableRule::Full),
    ("user_vault_team_members", TableRule::Full),
    ("users", TableRule::Full),
    ("vault_devices", TableRule::Full),
    ("vault_objects", TableRule::Full),
    ("vault_team_members", TableRule::Full),
    ("vcs_activity_commits", TableRule::Full),
    ("vcs_activity_reports", TableRule::Full),
    ("vcs_author_features", TableRule::Full),
    ("vcs_authors", TableRule::Full),
    ("vcs_forge_lookups", TableRule::Full),
    (
        "vm_lifecycle_events",
        TableRule::NotMigrated {
            because: "VmLifecycleStore (ah-local-db/src/vm_lifecycle.rs:117-123) is used only by ah-vm-lifecycle's manager (manager.rs:132), which nothing outside that crate calls (hub-ha ruling, 2026-12-01)",
        },
    ),
    (
        "vm_provisioning_attempts",
        TableRule::NotMigrated {
            because: "VmLifecycleStore (ah-local-db/src/vm_lifecycle.rs:117-123) is used only by ah-vm-lifecycle's manager (manager.rs:132), which nothing outside that crate calls (hub-ha ruling, 2026-12-01)",
        },
    ),
    ("webui_sessions", TableRule::Full),
    ("workflow_node_instances", TableRule::Full),
    ("workflow_runs", TableRule::Full),
    ("workspace_breaker_states", TableRule::Full),
    ("workspace_feed_checkpoints", TableRule::Full),
    ("workspace_feed_events", TableRule::Full),
    ("workspace_feed_refs", TableRule::Full),
    ("workspace_feed_repositories", TableRule::Full),
    ("workspaces", TableRule::Full),
];
