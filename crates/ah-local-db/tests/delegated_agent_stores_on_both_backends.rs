// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Delegated Agent Layer's stores (`DelegatedAgentsStore`: agents,
//! workspace templates, sessions, audit log, cost ledger, outbound counters
//! and pending drafts; `specs/Delegated-Agent-Layer.md` § "Database schema")
//! on both database backends.
//!
//! A hub on PostgreSQL opens these stores on its main database, so every
//! delegated-agent request, the audit-log reaper and the draft enqueuer must
//! work there as they do on SQLite (FHA-AREQ3, milestone FHA-M4 of
//! `milestones/2026-12-01-Hub-HA-On-PostgreSQL.milestones.org`; issue
//! `issues/2026-12-01-postgresql-mode-delegated-agent-stores-query-tables-postgresql-does-not-have.org`).
//! The same tests pin the rules both backends now share: the child rows carry
//! their agent's organization, the audit log admits no change but retention,
//! and the cost ledger and outbound counters add under concurrency without
//! losing a write.
//!
//! # Mocks
//!
//! None. Every test runs the real store over a real SQLite file and over the
//! ephemeral PostgreSQL of `scripts/with-ephemeral-postgres.sh`
//! (`DATABASE_URL`), both migrated by the real migration files. PostgreSQL is
//! mandatory: without `DATABASE_URL` the tests fail rather than pass on one
//! backend. Each test uses fresh organization ids, so tests sharing the
//! cluster's database never see each other's rows.

use std::borrow::Cow;
use std::collections::BTreeMap;

use ah_domain_types::delegated_agent::{
    AuditLogLevel, ContentFormat, DelegatedAgentStatus, EngagementFilter, OutboundKind,
    OutboundPolicy, SelfReflectionScope, SessionScope, SessionState,
};
use ah_local_db::delegated_agents::AUDIT_REDACTION_MARKER;
use ah_local_db::migrations::{SQLITE_MIGRATOR, run_sqlite_migrations};
use ah_local_db::{
    AuditLogFilter, Database, DelegatedAgentsStore, DraftAttachment, DraftDecision, DraftStatus,
    ListAgentsFilter, ListDraftsFilter, NewAuditLogEntry, NewDelegatedAgent,
    NewDelegatedAgentSession, NewPendingDraft, NewWorkspaceTemplate, PoolConfig, PostgresConfig,
    SslMode,
};
use chrono::{Duration, Utc};
use sqlx::migrate::Migrator;
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{ConnectOptions as _, Row as _};

/// The migration this file tests; the SQLite backfill test migrates to just
/// below it first.
const MIGRATION_VERSION: i64 = 20261204000200;

/// The seven relations, in dependency order.
const TABLES: [&str; 7] = [
    "delegated_agents",
    "delegated_agent_workspace_templates",
    "delegated_agent_sessions",
    "delegated_agent_audit_log",
    "delegated_agent_cost_ledger",
    "delegated_agent_outbound_counters",
    "delegated_agent_pending_drafts",
];

fn postgres_url() -> String {
    let url = std::env::var("DATABASE_URL").expect(
        "DATABASE_URL must name the ephemeral PostgreSQL the test recipes provide; \
         refusing a vacuous pass",
    );
    assert!(
        url.starts_with("postgres"),
        "DATABASE_URL must be PostgreSQL, got {url}"
    );
    url
}

async fn open_postgres() -> Database {
    let config = PostgresConfig {
        pool: PoolConfig {
            min_connections: 1,
            max_connections: 8,
            connect_timeout: 10,
            ..Default::default()
        },
        ssl_mode: SslMode::Prefer,
        require_ssl: false,
        ..Default::default()
    };
    Database::open_postgres(&postgres_url(), &config)
        .await
        .expect("postgres opens and migrates")
}

/// Both backends, labelled: a SQLite file in `dir` and the ephemeral
/// PostgreSQL.
async fn both_backends(dir: &tempfile::TempDir) -> Vec<(&'static str, Database)> {
    let sqlite = Database::open_sqlite_path(&dir.path().join("hub.sqlite"), &PoolConfig::default())
        .await
        .expect("open SQLite");
    vec![("sqlite", sqlite), ("postgres", open_postgres().await)]
}

fn org() -> String {
    uuid::Uuid::new_v4().to_string()
}

fn new_agent(org_id: &str, level: AuditLogLevel) -> NewDelegatedAgent {
    NewDelegatedAgent {
        org_id: org_id.to_string(),
        workspace_id: "fixture-workspace".into(),
        name: "fixture-agent".into(),
        purpose: "fixture".into(),
        created_by_ah_user_id: "fixture-user".into(),
        status: DelegatedAgentStatus::Active,
        sandbox_profile_id: "profile-1".into(),
        workspace_template_id: "tpl-1".into(),
        session_scope: SessionScope::Thread,
        session_ttl_secs: 3600,
        session_max_messages: 30,
        session_max_concurrent: 5,
        ampa_adapter_installs: vec!["install-1".into()],
        custom_tools_per_adapter: BTreeMap::new(),
        network_agnostic_tools: vec![],
        external_mcp_tools: vec![],
        self_reflection_tool_enabled: true,
        self_reflection_scope: SelfReflectionScope::OwnActivity,
        self_reflection_max_lookback_days: 30,
        feeds: vec![],
        mention_triggers: vec![],
        follow_list: vec![],
        rate_inbound_per_hour: 100,
        engagement_filter: EngagementFilter::default(),
        outbound_policy: OutboundPolicy::DraftForApproval {
            approver_user_ids: vec!["fixture-user".into()],
            approval_timeout_secs: 3600,
        },
        output_filters: vec![],
        rate_outbound_per_hour: 10,
        rate_outbound_per_day: 50,
        rate_outbound_per_target_per_day: 3,
        cost_budget_per_month_usd: 50.5,
        display_name: "Fixture Agent".into(),
        avatar_url: None,
        bio: Some("an invented agent".into()),
        cannot_impersonate: vec![],
        audit_log_level: level,
        audit_retention_days: 30,
        allow_lower_tier_sandbox: false,
        allow_wildcard_egress: true,
    }
}

fn new_session(agent_id: &str, scope_key: &str) -> NewDelegatedAgentSession {
    let now = Utc::now();
    NewDelegatedAgentSession {
        delegated_agent_id: agent_id.to_string(),
        scope_key: scope_key.to_string(),
        sandbox_handle: b"fixture-sandbox".to_vec(),
        workspace_path: "/tmp/fixture-ws".into(),
        executor_id: "fixture-executor".into(),
        started_at: now,
        last_activity_at: now,
        expires_at: now + Duration::seconds(3600),
        message_count: 0,
        state: SessionState::Active,
    }
}

fn new_draft(agent_id: &str, session_id: &str, expires_in: Duration) -> NewPendingDraft {
    NewPendingDraft {
        delegated_agent_id: agent_id.into(),
        session_id: session_id.into(),
        scope_key: "thread:1".into(),
        target_install_id: "install-1".into(),
        target_reference: serde_json::json!({"thread_id": "th-1"}),
        kind: OutboundKind::Post,
        body: "a fixture reply".into(),
        body_format: ContentFormat::Markdown,
        rendering_hints: serde_json::json!({"display_name": "Fixture"}),
        attachments: vec![DraftAttachment {
            source: "blob://fixture".into(),
            mime_type: "image/png".into(),
            alt_text: Some("fixture".into()),
        }],
        created_at: Utc::now(),
        expires_at: Utc::now() + expires_in,
        correlated_notification_id: format!("notif-{}", uuid::Uuid::now_v7()),
    }
}

/// The organization stored on one child row (`table` keyed by `id`).
async fn stored_org(db: &Database, table: &str, id: &str) -> String {
    let sql = ah_local_db::dialect::portable(
        db.pool(),
        &format!("SELECT org_id FROM {table} WHERE CAST(id AS TEXT) = ?"),
    )
    .await
    .expect("dialect");
    sqlx::query_scalar(&sql)
        .bind(id)
        .fetch_one(db.pool())
        .await
        .unwrap_or_else(|error| panic!("read {table}.org_id: {error}"))
}

/// Agents and workspace templates: created, read back field for field,
/// listed only in their organization, patched and soft-deleted.
#[tokio::test]
async fn agents_and_templates_round_trip_on_both_backends() {
    let dir = tempfile::tempdir().expect("tempdir");
    for (backend, db) in both_backends(&dir).await {
        let store = DelegatedAgentsStore::new(db.pool());
        let (org_a, org_b) = (org(), org());
        let agent = store
            .create_agent(&new_agent(&org_a, AuditLogLevel::Detailed))
            .await
            .unwrap_or_else(|error| panic!("{backend}: create agent: {error}"));
        let got = store.get_agent(&agent.id, &org_a).await.expect("get").expect("found");
        assert_eq!(got, agent, "{backend}");
        assert!(
            store.get_agent(&agent.id, &org_b).await.expect("get").is_none(),
            "{backend}"
        );
        assert_eq!(got.cost_budget_per_month_usd, 50.5, "{backend}");
        assert!(
            got.allow_wildcard_egress && got.self_reflection_tool_enabled,
            "{backend}"
        );

        let listed = store
            .list_agents(&ListAgentsFilter {
                org_id: org_a.clone(),
                workspace_id: None,
                status: None,
                include_revoked: false,
            })
            .await
            .expect("list");
        assert_eq!(listed.len(), 1, "{backend}");

        let patched = store
            .update_agent(
                &agent.id,
                &org_a,
                &ah_local_db::DelegatedAgentPatch {
                    display_name: Some("Renamed Fixture".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap_or_else(|error| panic!("{backend}: patch: {error}"));
        assert_eq!(patched.display_name, "Renamed Fixture", "{backend}");
        store
            .set_paused_due_to_cost_budget(&agent.id, &org_a, true)
            .await
            .unwrap_or_else(|error| panic!("{backend}: pause: {error}"));

        let template = store
            .create_template(&NewWorkspaceTemplate {
                org_id: org_a.clone(),
                name: "fixture-template".into(),
                description: Some("invented".into()),
                components: vec![],
                ephemeral_dirs: vec!["notes/".into()],
                created_by_ah_user_id: "fixture-user".into(),
            })
            .await
            .unwrap_or_else(|error| panic!("{backend}: create template: {error}"));
        assert_eq!(
            store.get_template(&template.id, &org_a).await.expect("get").as_ref(),
            Some(&template),
            "{backend}"
        );
        assert_eq!(
            store.list_templates(&org_a).await.expect("list").len(),
            1,
            "{backend}"
        );
        assert!(
            store.list_templates(&org_b).await.expect("list").is_empty(),
            "{backend}"
        );
        store.delete_template(&template.id, &org_a).await.expect("delete template");

        store
            .delete_agent(&agent.id, &org_a)
            .await
            .unwrap_or_else(|error| panic!("{backend}: delete: {error}"));
        let revoked = store.get_agent(&agent.id, &org_a).await.expect("get").expect("kept");
        assert_eq!(revoked.status, DelegatedAgentStatus::Revoked, "{backend}");
    }
}

/// Sessions: created with their agent's organization, found by scope,
/// counted, moved through states, touched and expired.
#[tokio::test]
async fn sessions_carry_their_agents_org_on_both_backends() {
    let dir = tempfile::tempdir().expect("tempdir");
    for (backend, db) in both_backends(&dir).await {
        let store = DelegatedAgentsStore::new(db.pool());
        let org_a = org();
        let agent = store
            .create_agent(&new_agent(&org_a, AuditLogLevel::Detailed))
            .await
            .expect("agent");
        let session = store
            .create_session(&new_session(&agent.id, "thread:1"))
            .await
            .unwrap_or_else(|error| panic!("{backend}: create session: {error}"));
        assert_eq!(
            stored_org(&db, "delegated_agent_sessions", &session.id).await,
            org_a,
            "{backend}: the session carries its agent's organization"
        );
        assert_eq!(
            store
                .find_active_session_by_scope(&agent.id, "thread:1")
                .await
                .expect("find")
                .map(|found| found.id),
            Some(session.id.clone()),
            "{backend}"
        );
        assert_eq!(
            store.count_sessions_for_scope(&agent.id, "thread:1").await.expect("count"),
            1
        );
        assert_eq!(
            store.count_active_sessions(&agent.id).await.expect("count"),
            1,
            "{backend}"
        );
        assert_eq!(
            store.list_active_sessions(&agent.id).await.expect("list").len(),
            1
        );

        let later = Utc::now() + Duration::seconds(60);
        store
            .touch_session(&session.id, later, later + Duration::seconds(10))
            .await
            .unwrap_or_else(|error| panic!("{backend}: touch: {error}"));
        let expired = store
            .find_expired_sessions(later + Duration::seconds(3600))
            .await
            .expect("expired");
        assert!(
            expired.iter().any(|found| found.id == session.id),
            "{backend}"
        );
        store
            .update_session_state(&session.id, &SessionState::Terminated)
            .await
            .unwrap_or_else(|error| panic!("{backend}: state: {error}"));
        assert!(
            store
                .find_active_session_by_scope(&agent.id, "thread:1")
                .await
                .expect("find")
                .is_none(),
            "{backend}"
        );
        assert_eq!(
            store
                .find_latest_session_by_scope_any_state(&agent.id, "thread:1")
                .await
                .expect("find")
                .map(|found| found.state),
            Some(SessionState::Terminated),
            "{backend}"
        );
    }
}

/// The audit log carries its agent's organization, lists in time order, and
/// admits no change but retention: an arbitrary UPDATE is refused, the
/// redaction marker is admitted (again, too), the reaper still redacts and
/// deletes past retention.
#[tokio::test]
async fn audit_log_admits_only_retention_on_both_backends() {
    let dir = tempfile::tempdir().expect("tempdir");
    for (backend, db) in both_backends(&dir).await {
        let store = DelegatedAgentsStore::new(db.pool());
        let org_a = org();
        let agent = store
            .create_agent(&new_agent(&org_a, AuditLogLevel::Summary))
            .await
            .expect("agent");
        let now = Utc::now();
        let mut ids = Vec::new();
        for (age_days, kind) in [(40, "inbound"), (35, "outbound"), (1, "tool_call")] {
            let entry = store
                .record_audit_log(&NewAuditLogEntry {
                    delegated_agent_id: agent.id.clone(),
                    session_id: None,
                    ts: now - Duration::days(age_days),
                    kind: kind.to_string(),
                    payload: serde_json::json!({"body": format!("fixture {kind}")}),
                    redactions_applied: None,
                })
                .await
                .unwrap_or_else(|error| panic!("{backend}: record: {error}"));
            ids.push(entry.id);
        }
        assert_eq!(
            stored_org(&db, "delegated_agent_audit_log", &ids[0].to_string()).await,
            org_a,
            "{backend}: the entry carries its agent's organization"
        );
        let page = store
            .list_audit_log(&AuditLogFilter {
                delegated_agent_id: agent.id.clone(),
                session_id: None,
                since: None,
                until: None,
                kind: None,
                limit: 10,
                page_cursor: None,
            })
            .await
            .unwrap_or_else(|error| panic!("{backend}: list: {error}"));
        assert_eq!(page.entries.len(), 3, "{backend}");
        let mut times: Vec<_> = page.entries.iter().map(|entry| entry.ts).collect();
        let listed = times.clone();
        times.sort();
        assert!(
            listed == times || listed.iter().rev().cloned().collect::<Vec<_>>() == times,
            "{backend}: the log lists in time order, got {listed:?}"
        );

        let latest = ids[2];
        let update = |sql: &str| {
            let sql = sql.to_string();
            let pool = db.pool().clone();
            async move {
                let sql = ah_local_db::dialect::portable(&pool, &sql).await.expect("dialect");
                sqlx::query(&sql).bind(latest).execute(&pool).await
            }
        };
        let refused =
            update("UPDATE delegated_agent_audit_log SET kind = 'forged' WHERE id = ?").await;
        assert!(
            refused.is_err(),
            "{backend}: a rewrite of the kind is refused"
        );
        let marker = AUDIT_REDACTION_MARKER.as_bytes().to_vec();
        for attempt in ["redact", "redact again"] {
            let sql = ah_local_db::dialect::portable(
                db.pool(),
                "UPDATE delegated_agent_audit_log SET payload = ? WHERE id = ?",
            )
            .await
            .expect("dialect");
            sqlx::query(&sql)
                .bind(&marker)
                .bind(ids[2])
                .execute(db.pool())
                .await
                .unwrap_or_else(|error| panic!("{backend}: {attempt}: {error}"));
        }
        let sql = ah_local_db::dialect::portable(
            db.pool(),
            "UPDATE delegated_agent_audit_log SET payload = ? WHERE id = ?",
        )
        .await
        .expect("dialect");
        let rewrite = sqlx::query(&sql)
            .bind(b"{\"body\":\"rewritten\"}".to_vec())
            .bind(ids[1])
            .execute(db.pool())
            .await;
        assert!(
            rewrite.is_err(),
            "{backend}: a rewrite of the payload is refused"
        );

        // Summary retention redacts the two old rows, keeping them.
        let (deleted, redacted) = store
            .prune_audit_log_for_retention(&agent.id, &org_a, now)
            .await
            .unwrap_or_else(|error| panic!("{backend}: prune: {error}"));
        assert_eq!((deleted, redacted), (0, 2), "{backend}");
        // A retention DELETE is the reaper's, and stays allowed.
        let sql = ah_local_db::dialect::portable(
            db.pool(),
            "DELETE FROM delegated_agent_audit_log WHERE id = ?",
        )
        .await
        .expect("dialect");
        sqlx::query(&sql)
            .bind(ids[0])
            .execute(db.pool())
            .await
            .unwrap_or_else(|error| panic!("{backend}: retention delete: {error}"));
        let left = store
            .read_audit_log_for_self_reflection(
                &org_a,
                &agent.id,
                SelfReflectionScope::OwnActivity,
                None,
                None,
                10,
            )
            .await
            .unwrap_or_else(|error| panic!("{backend}: self reflection: {error}"));
        assert!(left.len() <= 2, "{backend}");
    }
}

/// The cost ledger and the outbound counters accumulate, and report the
/// value each call produced.
#[tokio::test]
async fn ledger_and_counters_accumulate_on_both_backends() {
    let dir = tempfile::tempdir().expect("tempdir");
    for (backend, db) in both_backends(&dir).await {
        let store = DelegatedAgentsStore::new(db.pool());
        let org_a = org();
        let now = Utc::now();
        let mut totals = Vec::new();
        for cents in [120, 30, 5] {
            totals.push(
                store
                    .add_cost_cents(&org_a, "fixture-agent", "2026-12", cents, now)
                    .await
                    .unwrap_or_else(|error| panic!("{backend}: add cost: {error}")),
            );
        }
        assert_eq!(totals, vec![120, 150, 155], "{backend}");
        let mut counts = Vec::new();
        for _ in 0..3 {
            counts.push(
                store
                    .increment_outbound_counter(
                        &org_a,
                        "fixture-agent",
                        "hour",
                        "2026-12-03T10",
                        now,
                    )
                    .await
                    .unwrap_or_else(|error| panic!("{backend}: increment: {error}")),
            );
        }
        assert_eq!(counts, vec![1, 2, 3], "{backend}");
        assert_eq!(
            store
                .read_outbound_counter(&org_a, "fixture-agent", "hour", "2026-12-03T10")
                .await
                .expect("read"),
            3,
            "{backend}"
        );
    }
}

/// Two writers adding to one ledger month and one counter bucket at once
/// lose nothing, and no two calls report the same running value.
#[tokio::test]
async fn concurrent_writers_lose_nothing_on_both_backends() {
    const PER_WRITER: i64 = 25;
    let dir = tempfile::tempdir().expect("tempdir");
    for (backend, db) in both_backends(&dir).await {
        let org_a = org();
        let pool = db.pool().clone();
        let mut writers = Vec::new();
        for _ in 0..2 {
            let pool = pool.clone();
            let org_a = org_a.clone();
            writers.push(tokio::spawn(async move {
                let store = DelegatedAgentsStore::new(&pool);
                let mut seen = Vec::new();
                for _ in 0..PER_WRITER {
                    let total = store
                        .add_cost_cents(&org_a, "fixture-agent", "2026-12", 1, Utc::now())
                        .await
                        .expect("add cost");
                    let count = store
                        .increment_outbound_counter(
                            &org_a,
                            "fixture-agent",
                            "day",
                            "2026-12-03",
                            Utc::now(),
                        )
                        .await
                        .expect("increment");
                    seen.push((total, count));
                }
                seen
            }));
        }
        let mut totals = Vec::new();
        let mut counts = Vec::new();
        for writer in writers {
            for (total, count) in writer.await.expect("writer") {
                totals.push(total);
                counts.push(count as i64);
            }
        }
        totals.sort_unstable();
        counts.sort_unstable();
        let expected: Vec<i64> = (1..=2 * PER_WRITER).collect();
        assert_eq!(
            totals, expected,
            "{backend}: every addition counted once, each total distinct"
        );
        assert_eq!(
            counts, expected,
            "{backend}: every increment counted once, each count distinct"
        );
    }
}

/// Pending drafts: created with their agent's organization, listed, decided,
/// sent and expired.
#[tokio::test]
async fn pending_drafts_carry_their_agents_org_on_both_backends() {
    let dir = tempfile::tempdir().expect("tempdir");
    for (backend, db) in both_backends(&dir).await {
        let store = DelegatedAgentsStore::new(db.pool());
        let org_a = org();
        let agent = store
            .create_agent(&new_agent(&org_a, AuditLogLevel::Detailed))
            .await
            .expect("agent");
        let session = store
            .create_session(&new_session(&agent.id, "thread:1"))
            .await
            .expect("session");
        let draft = store
            .create_draft(&new_draft(&agent.id, &session.id, Duration::seconds(3600)))
            .await
            .unwrap_or_else(|error| panic!("{backend}: create draft: {error}"));
        assert_eq!(
            stored_org(&db, "delegated_agent_pending_drafts", &draft.id).await,
            org_a,
            "{backend}: the draft carries its agent's organization"
        );
        assert!(
            store.get_draft(&draft.id, &org_a).await.expect("get").is_some(),
            "{backend}"
        );
        assert!(
            store.get_draft(&draft.id, &org()).await.expect("get").is_none(),
            "{backend}"
        );
        let pending = store
            .list_drafts(&ListDraftsFilter {
                delegated_agent_id: agent.id.clone(),
                org_id: org_a.clone(),
                status: Some(DraftStatus::Pending),
                limit: 10,
            })
            .await
            .unwrap_or_else(|error| panic!("{backend}: list: {error}"));
        assert_eq!(pending.len(), 1, "{backend}");
        store
            .record_decision(
                &draft.id,
                &org_a,
                DraftDecision::Approve,
                "fixture-user",
                None,
                None,
            )
            .await
            .unwrap_or_else(|error| panic!("{backend}: decide: {error}"));
        store
            .mark_draft_sent(
                &draft.id,
                &org_a,
                Utc::now(),
                "msg-1",
                &serde_json::json!({"k": 1}),
            )
            .await
            .unwrap_or_else(|error| panic!("{backend}: sent: {error}"));

        let stale = store
            .create_draft(&new_draft(&agent.id, &session.id, Duration::seconds(-60)))
            .await
            .expect("stale draft");
        let expired = store
            .expire_drafts_past_deadline(Utc::now())
            .await
            .unwrap_or_else(|error| panic!("{backend}: expire: {error}"));
        assert!(expired >= 1, "{backend}");
        let got = store.get_draft(&stale.id, &org_a).await.expect("get").expect("found");
        assert_eq!(got.status, DraftStatus::Expired, "{backend}");
    }
}

/// The columns of `table` on `db`, sorted.
async fn columns_of(db: &Database, table: &str) -> Vec<String> {
    let sql = if ah_local_db::db_time::backend_is_postgres(db.pool())
        .await
        .expect("probe the backend")
    {
        "SELECT CAST(column_name AS TEXT) AS name FROM information_schema.columns \
         WHERE table_schema = current_schema() AND table_name = $1"
    } else {
        "SELECT name FROM pragma_table_info(?)"
    };
    let mut names: Vec<String> = sqlx::query_scalar(sql)
        .bind(table)
        .fetch_all(db.pool())
        .await
        .unwrap_or_else(|error| panic!("read the columns of {table}: {error}"));
    names.sort();
    names
}

/// A cutover copies every column, so the PostgreSQL relations have exactly
/// the SQLite columns.
#[tokio::test]
async fn delegated_agent_tables_have_the_same_columns_on_both_backends() {
    let dir = tempfile::tempdir().expect("tempdir");
    let backends = both_backends(&dir).await;
    for table in TABLES {
        let sqlite = columns_of(&backends[0].1, table).await;
        let postgres = columns_of(&backends[1].1, table).await;
        assert!(!sqlite.is_empty(), "{table} exists on SQLite");
        assert_eq!(
            postgres, sqlite,
            "{table}: PostgreSQL columns differ from SQLite"
        );
    }
}

/// The SQLite trigger compares a new payload with exactly the marker the
/// store writes.
#[test]
fn the_sqlite_audit_trigger_names_the_stores_redaction_marker() {
    let migration = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("migrations/20261204000200_delegated_agent_postgres_stores.up.sql"),
    )
    .expect("read the SQLite migration");
    assert!(
        migration.contains(&format!("CAST('{AUDIT_REDACTION_MARKER}' AS BLOB)")),
        "the trigger must compare against AUDIT_REDACTION_MARKER exactly"
    );
}

/// On an existing SQLite database the migration backfills each child row's
/// organization from its agent; an audit row whose agent is gone (the log has
/// no foreign key) keeps '', which no tenant sees, and the migration does not
/// fail on it.
#[tokio::test]
async fn the_sqlite_migration_backfills_child_orgs_and_keeps_orphans_empty() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut connection = SqliteConnectOptions::new()
        .filename(dir.path().join("before.sqlite"))
        .create_if_missing(true)
        .connect()
        .await
        .expect("open sqlite");
    let before = Migrator {
        migrations: Cow::Owned(
            SQLITE_MIGRATOR
                .iter()
                .filter(|migration| migration.version < MIGRATION_VERSION)
                .cloned()
                .collect(),
        ),
        ..Migrator::DEFAULT
    };
    run_sqlite_migrations(&mut connection, &before)
        .await
        .expect("migrate to just before");
    let org_a = org();
    let now = Utc::now().to_rfc3339();
    sqlx::raw_sql(&format!(
        "INSERT INTO delegated_agents (id, org_id, workspace_id, name, purpose, \
           created_by_ah_user_id, created_at, updated_at, status, sandbox_profile_id, \
           workspace_template_id, session_scope, session_ttl_secs, session_max_messages, \
           session_max_concurrent, ampa_adapter_installs, custom_tools_per_adapter, \
           network_agnostic_tools, external_mcp_tools, self_reflection_tool_enabled, \
           self_reflection_scope, self_reflection_max_lookback_days, feeds, mention_triggers, \
           follow_list, rate_inbound_per_hour, engagement_filter, outbound_policy, \
           output_filters, rate_outbound_per_hour, rate_outbound_per_day, \
           rate_outbound_per_target_per_day, cost_budget_per_month_usd, display_name, \
           cannot_impersonate, audit_log_level, audit_retention_days) \
         VALUES ('agent-1', '{org_a}', 'w', 'n', 'p', 'u', '{now}', '{now}', 'active', 'p', 't', \
           'thread', 1, 1, 1, x'5b5d', x'7b7d', x'5b5d', x'5b5d', 0, 'own_activity', 1, x'5b5d', \
           x'5b5d', x'5b5d', 1, x'7b7d', x'7b7d', x'5b5d', 1, 1, 1, 1.0, 'd', x'5b5d', \
           'summary', 1); \
         INSERT INTO delegated_agent_sessions (id, delegated_agent_id, scope_key, sandbox_handle, \
           workspace_path, executor_id, started_at, last_activity_at, expires_at, state) \
         VALUES ('session-1', 'agent-1', 's', x'00', '/w', 'e', '{now}', '{now}', '{now}', 'active'); \
         INSERT INTO delegated_agent_audit_log (delegated_agent_id, ts, kind, payload) \
         VALUES ('agent-1', '{now}', 'inbound', x'7b7d'), ('agent-gone', '{now}', 'inbound', x'7b7d');"
    ))
    .execute(&mut connection)
    .await
    .expect("seed rows written before the migration");
    run_sqlite_migrations(&mut connection, &SQLITE_MIGRATOR)
        .await
        .expect("the migration does not fail on an orphan row");
    let session_org: String =
        sqlx::query_scalar("SELECT org_id FROM delegated_agent_sessions WHERE id = 'session-1'")
            .fetch_one(&mut connection)
            .await
            .expect("session org");
    assert_eq!(session_org, org_a);
    let rows = sqlx::query(
        "SELECT delegated_agent_id, org_id FROM delegated_agent_audit_log ORDER BY delegated_agent_id",
    )
    .fetch_all(&mut connection)
    .await
    .expect("audit orgs");
    let orgs: Vec<(String, String)> = rows
        .iter()
        .map(|row| (row.get("delegated_agent_id"), row.get("org_id")))
        .collect();
    assert_eq!(
        orgs,
        vec![
            ("agent-1".to_string(), org_a.clone()),
            ("agent-gone".to_string(), String::new())
        ],
        "the orphan keeps ''"
    );
}
