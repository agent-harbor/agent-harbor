// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Batch K2c-1, owner decision D8 (`specs/Executor-Enrollment.md` §3.1.1,
//! §6.3): a hosted session's end is delivered to its executor as one durable
//! `EndSession` command.
//!
//! A session ends when its row is deleted (`SessionStore::delete`, which
//! deletes its placement, the route of every post-run surface to its
//! executor), and the command is enqueued in the delete's own transaction.
//! The reaper's deadline pass emits it through `end_session`. Both are
//! idempotent. A placement reaching a terminal status (its run succeeding,
//! failing, merged back, withdrawn or cancelled) does **not** end the
//! session: its diff, file reads, review, recording and forks are still
//! served from its executor afterwards.
//!
//! Real migrated schema, on SQLite and on PostgreSQL (`DATABASE_URL`, the
//! `just test-*` recipes' ephemeral cluster; its absence fails the test).

#[path = "support/test_log.rs"]
mod test_log;

use ah_local_db::{
    CommandState, CommandStore, Database, HostedExecutorAssignmentStore,
    NewHostedExecutorAssignment, OwnedExecutor, PoolConfig, PostgresConfig, SessionRecord,
    SessionStore, SslMode, TenantContext, TenantId, end_session_command_id, shard_id_for,
};
use test_log::TestLog;

const ORG: &str = "33333333-3333-4333-8333-333333333333";

async fn open_postgres() -> Database {
    let url = std::env::var("DATABASE_URL").expect(
        "DATABASE_URL must name the ephemeral PostgreSQL the `just test-*` recipes provide; \
         refusing a vacuous pass",
    );
    assert!(
        url.starts_with("postgres"),
        "DATABASE_URL must be PostgreSQL, got {url}"
    );
    let config = PostgresConfig {
        pool: PoolConfig {
            min_connections: 1,
            max_connections: 4,
            connect_timeout: 10,
            ..Default::default()
        },
        ssl_mode: SslMode::Prefer,
        require_ssl: false,
        ..Default::default()
    };
    let db = Database::open_postgres(&url, &config)
        .await
        .expect("postgres opens and migrates");
    sqlx::query(
        "INSERT INTO orgs (id, name, slug, status) VALUES ($1::uuid, 'o', 'k2c1-hosted-session-end', \
         'active') ON CONFLICT (id) DO NOTHING",
    )
    .bind(ORG)
    .execute(db.pool())
    .await
    .expect("seed the org");
    db
}

fn session(id: &str) -> SessionRecord {
    SessionRecord {
        id: id.to_string(),
        task_id: None,
        role: None,
        project_id: None,
        repo_id: None,
        workspace_id: None,
        agent_id: None,
        runtime_id: None,
        multiplexer_kind: None,
        mux_session: None,
        mux_window: None,
        pane_left: None,
        pane_right: None,
        pid_agent: None,
        status: "queued".to_string(),
        log_path: None,
        workspace_path: None,
        started_at: "2026-11-05T00:00:00Z".to_string(),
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
    }
}

/// Place `session_id` on its own executor (`exec-<session_id>`).
async fn place(db: &Database, tenant: &TenantContext, session_id: &str) -> String {
    SessionStore::new(db.pool(), tenant)
        .insert(&session(session_id))
        .await
        .expect("session");
    let executor = format!("exec-{session_id}");
    HostedExecutorAssignmentStore::new(db.pool())
        .assign(NewHostedExecutorAssignment {
            session_id,
            org_id: ORG,
            team_id: None,
            executor_id: &executor,
            executor_session_id: &format!("{session_id}-on-executor"),
            command_id: &format!("launch-{session_id}"),
            request_payload: r#"{"method":"heartbeat","executor_id":"x"}"#,
        })
        .await
        .expect("assign");
    executor
}

/// Every `EndSession` deliverable to `executor`, claimed (so each is counted
/// once), as `(command_id, payload)`.
async fn end_sessions_for(db: &Database, executor: &str) -> Vec<ah_local_db::ClaimedCommand> {
    let store = CommandStore::new(db.pool());
    let mut claimed = Vec::new();
    while let Some(command) = store
        .claim_next_for("gateway-test", &[OwnedExecutor::in_org(executor, ORG)], 60)
        .await
        .expect("claim")
    {
        claimed.push(command);
    }
    claimed
}

/// Assert `commands` is exactly `session_id`'s one `EndSession`, naming the
/// session as the executor knows it.
fn assert_end_session(
    commands: &[ah_local_db::ClaimedCommand],
    session_id: &str,
    what: &str,
    log: &TestLog,
) {
    assert_eq!(
        commands.len(),
        1,
        "{what}: exactly one EndSession; log: {}",
        log.path().display()
    );
    let command = &commands[0];
    assert_eq!(command.command_id, end_session_command_id(session_id));
    assert_eq!(command.verb, "end_session");
    assert!(command.idempotent);
    assert_eq!(command.org_id, ORG);
    assert_eq!(command.shard_id, shard_id_for(ORG, "session", session_id));
    let payload: serde_json::Value =
        serde_json::from_str(command.payload.as_deref().expect("payload")).expect("json");
    assert_eq!(
        payload,
        serde_json::json!({"request": {"method": "end_session", "session_id": format!("{session_id}-on-executor")}}),
        "{what}: it names the session as the executor knows it"
    );
}

async fn scenario(db: Database, backend: &str) {
    let mut log = TestLog::new(&format!("hosted-session-end-{backend}"));
    let tenant = TenantContext::new(TenantId::new(ORG).expect("tenant"));
    let run = uuid::Uuid::new_v4().simple().to_string();
    let store = HostedExecutorAssignmentStore::new(db.pool());
    let sessions = SessionStore::new(db.pool(), &tenant);

    // A run ending, whichever way, leaves its session to be read: no
    // EndSession for any status a placement goes through.
    let paths: [(&str, &[&str]); 6] = [
        ("completed", &["running", "succeeded"]),
        ("failed", &["running", "failed"]),
        ("withdrawn", &["cancelled"]),
        ("merged", &["running", "merging", "succeeded"]),
        ("ended-twice", &["running", "failed", "failed", "succeeded"]),
        ("still-running", &["running"]),
    ];
    for (name, statuses) in paths {
        let session_id = format!("{name}-{run}");
        let executor = place(&db, &tenant, &session_id).await;
        for status in statuses {
            assert!(store.set_status(&session_id, status).await.expect("set status"));
        }
        let commands = end_sessions_for(&db, &executor).await;
        log.record(format!("{name}: {commands:?}"));
        assert!(
            commands.is_empty(),
            "{name}: a run that ended has not ended its session; log: {}",
            log.path().display()
        );

        // Deleting the session ends it: one EndSession, in the delete's
        // transaction, whatever its placement's status was.
        sessions.delete(&session_id).await.expect("delete");
        assert!(
            store.get(&session_id).await.expect("read placement").is_none(),
            "{name}: the placement went with the row"
        );
        let commands = end_sessions_for(&db, &executor).await;
        log.record(format!("{name} deleted: {commands:?}"));
        assert_end_session(&commands, &session_id, name, &log);
        // A second delete (a retried DELETE) deletes nothing and ends nothing.
        sessions.delete(&session_id).await.expect("delete again");
        assert!(end_sessions_for(&db, &executor).await.is_empty());
    }

    // The reaper's deadline pass: `end_session`, idempotently, whatever the
    // placement's status; a later delete adds no second one.
    let reaped = format!("reaped-{run}");
    let executor = place(&db, &tenant, &reaped).await;
    store.set_status(&reaped, "running").await.expect("running");
    assert!(store.end_session(&reaped).await.expect("end"));
    assert!(store.end_session(&reaped).await.expect("end again"));
    sessions.delete(&reaped).await.expect("delete");
    let commands = end_sessions_for(&db, &executor).await;
    assert_end_session(&commands, &reaped, "reaped", &log);
    assert_eq!(
        CommandStore::new(db.pool())
            .state_of(&end_session_command_id(&reaped))
            .await
            .unwrap(),
        Some(CommandState::Claimed)
    );
    // A session never placed has nothing to end, and deleting one enqueues
    // nothing.
    assert!(!store.end_session(&format!("never-placed-{run}")).await.expect("unplaced"));
    let unplaced = format!("unplaced-{run}");
    sessions.insert(&session(&unplaced)).await.expect("unplaced session");
    sessions.delete(&unplaced).await.expect("delete unplaced");
    assert_eq!(
        CommandStore::new(db.pool())
            .state_of(&end_session_command_id(&unplaced))
            .await
            .unwrap(),
        None
    );

    // Another organization's delete of this organization's session deletes
    // nothing, and ends nothing.
    let foreign = format!("foreign-{run}");
    let executor = place(&db, &tenant, &foreign).await;
    let other = TenantContext::new(
        TenantId::new("44444444-4444-4444-8444-444444444444").expect("other tenant"),
    );
    SessionStore::new(db.pool(), &other)
        .delete(&foreign)
        .await
        .expect("foreign delete");
    assert!(store.get(&foreign).await.expect("read placement").is_some());
    assert!(end_sessions_for(&db, &executor).await.is_empty());

    // The tenant-scoped store (the request path's) does the same. Its signed
    // organization context needs the hosted floor on PostgreSQL, which this
    // migrated-only schema does not have; the request path under forced
    // row-level security is covered end to end by
    // `ah-cli/tests/hosted_executor_workspace.rs`
    // (`a_hosted_session_ends_on_its_executor_when_deleted_not_when_its_run_ends`).
    if backend != "sqlite" {
        return;
    }
    let scoped = format!("scoped-{run}");
    let executor = place(&db, &tenant, &scoped).await;
    HostedExecutorAssignmentStore::for_database(&db, &tenant)
        .set_status(&scoped, "succeeded")
        .await
        .expect("scoped set status");
    assert!(end_sessions_for(&db, &executor).await.is_empty());
    SessionStore::for_database(&db, &tenant)
        .delete(&scoped)
        .await
        .expect("scoped delete");
    let commands = end_sessions_for(&db, &executor).await;
    assert_end_session(&commands, &scoped, "scoped", &log);
}

#[tokio::test]
async fn a_hosted_session_end_enqueues_exactly_one_end_session_sqlite() {
    scenario(Database::open_in_memory().await.expect("sqlite"), "sqlite").await;
}

#[tokio::test]
async fn a_hosted_session_end_enqueues_exactly_one_end_session_postgres() {
    scenario(open_postgres().await, "postgres").await;
}
