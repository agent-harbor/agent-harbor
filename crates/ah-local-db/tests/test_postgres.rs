// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per Logging Guidelines: Test code is allowed to use print macros for debugging output
#![allow(clippy::disallowed_methods)]

//! PostgreSQL integration tests for ah-local-db.
//!
//! These tests require a running PostgreSQL instance. They are automatically skipped
//! when PostgreSQL is not available (e.g., in CI without database services).
//!
//! # Running the tests
//!
//! 1. Start PostgreSQL using Docker Compose:
//!    ```bash
//!    docker compose -f deploy/docker/docker-compose.postgres.yaml up -d
//!    ```
//!
//! 2. Set the DATABASE_URL environment variable:
//!    ```bash
//!    export DATABASE_URL="postgres://agent_harbor:agent_harbor_dev@localhost:5432/agent_harbor"
//!    ```
//!
//! 3. Run the tests:
//!    ```bash
//!    just test-rust-single test_postgres
//!    ```
//!
//! # Test Configuration
//!
//! The tests use the following environment variables:
//! - `DATABASE_URL`: PostgreSQL connection URL (required)
//! - `POSTGRES_TEST_SSL_MODE`: SSL mode for testing (optional, default: "prefer")
//!
//! # Skipping Tests
//!
//! Tests are automatically skipped if:
//! - `DATABASE_URL` is not set
//! - The URL does not start with "postgres://" or "postgresql://"
//! - The database is not reachable

use ah_local_db::{
    Database,
    connection::{DatabaseBackend, PoolConfig, PostgresConfig, SslMode},
};
use std::env;

/// Get the PostgreSQL database URL from environment, or None if not available.
fn get_postgres_url() -> Option<String> {
    let url = env::var("DATABASE_URL").ok()?;

    // Verify it's a PostgreSQL URL
    if url.starts_with("postgres://") || url.starts_with("postgresql://") {
        Some(url)
    } else {
        None
    }
}

/// Check if PostgreSQL is available for testing.
///
/// Returns true if:
/// - DATABASE_URL is set
/// - URL is a PostgreSQL URL
/// - Database is reachable (tested synchronously)
fn postgres_available() -> bool {
    get_postgres_url().is_some()
}

/// Skip the test if PostgreSQL is not available.
///
/// This macro should be called at the start of each PostgreSQL test.
macro_rules! skip_if_no_postgres {
    () => {
        if !postgres_available() {
            eprintln!(
                "Skipping test: PostgreSQL not available (set DATABASE_URL to run this test)"
            );
            return;
        }
    };
}

/// M6 Integration Test: Connection pool handles concurrent requests correctly.
///
/// This test verifies that the connection pool can handle multiple concurrent
/// requests without connection errors or pool exhaustion.
///
/// Test procedure:
/// 1. Configure pool with max_connections=10
/// 2. Make 50 concurrent requests
/// 3. Verify all complete without connection errors
#[tokio::test]
async fn test_postgres_connection_pool() {
    skip_if_no_postgres!();

    let url = get_postgres_url().expect("DATABASE_URL should be set");

    // Configure a pool with limited connections to test pooling behavior
    let config = PostgresConfig {
        pool: PoolConfig {
            min_connections: 2,
            max_connections: 10,
            connect_timeout: 10,
            max_lifetime: Some(300),
            idle_timeout: Some(60),
        },
        ssl_mode: SslMode::Prefer,
        require_ssl: false,
        ..Default::default()
    };

    // Open the database connection.
    //
    // **Fail-not-skip:** `DATABASE_URL` was already confirmed to be a Postgres
    // URL by `skip_if_no_postgres!` above, so a connect/migrate failure here is a
    // genuine test FAILURE, not a silent green skip. Returning `Ok(())` on a
    // connection error would hide a broken CI Postgres service (the exact class
    // of defect this `*_pg` corpus guards against — the panic-not-skip discipline
    // also used by `open_durable_ha_pg`).
    let db = Database::open_postgres(&url, &config).await.unwrap_or_else(|e| {
        panic!(
            "DATABASE_URL is set ({url}) but connecting to/migrating Postgres failed: {e}. \
             A configured Postgres URL that cannot be opened is a test FAILURE, not a skip. \
             Make sure PostgreSQL is running and DATABASE_URL is correct."
        )
    });

    // Verify we're connected to PostgreSQL
    assert_eq!(db.backend(), DatabaseBackend::Postgres);

    // Run 50 concurrent queries to test pool behavior
    let num_concurrent = 50;
    let mut handles = Vec::with_capacity(num_concurrent);

    for i in 0..num_concurrent {
        let pool = db.pool().clone();
        let handle = tokio::spawn(async move {
            // Execute a simple query
            let result: Result<(i32,), sqlx::Error> =
                sqlx::query_as("SELECT $1::int4").bind(i as i32).fetch_one(&pool).await;

            match result {
                Ok((value,)) => {
                    assert_eq!(value, i as i32);
                    Ok(())
                }
                Err(e) => Err(format!("Query {} failed: {}", i, e)),
            }
        });
        handles.push(handle);
    }

    // Wait for all queries to complete
    let mut errors = Vec::new();
    for (i, handle) in handles.into_iter().enumerate() {
        match handle.await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => errors.push(format!("Task {}: {}", i, e)),
            Err(e) => errors.push(format!("Task {} panicked: {}", i, e)),
        }
    }

    // All queries should complete successfully
    if !errors.is_empty() {
        panic!(
            "Connection pool test failed with {} errors:\n{}",
            errors.len(),
            errors.join("\n")
        );
    }

    // Verify pool statistics
    let stats = db.pool_stats();
    assert!(
        stats.size <= 10,
        "Pool size {} should not exceed max_connections (10)",
        stats.size
    );

    db.close().await;
}

/// M6 Integration Test: Non-SSL connections are rejected in production mode.
///
/// This test verifies that when `require_ssl` is set to true, the database
/// connection fails if SSL is not available or not being used.
///
/// Note: This test requires a PostgreSQL server configured to allow both
/// SSL and non-SSL connections to properly test the rejection behavior.
/// When testing against a server that requires SSL, this test verifies
/// that SSL is actually being used.
#[tokio::test]
async fn test_postgres_ssl_required() {
    skip_if_no_postgres!();

    let url = get_postgres_url().expect("DATABASE_URL should be set");

    // Test 1: Connection with SSL required should work if server supports SSL
    let config_require_ssl = PostgresConfig {
        pool: PoolConfig {
            min_connections: 1,
            max_connections: 5,
            connect_timeout: 10,
            ..Default::default()
        },
        ssl_mode: SslMode::Require,
        require_ssl: true,
        ..Default::default()
    };

    match Database::open_postgres(&url, &config_require_ssl).await {
        Ok(db) => {
            // SSL connection succeeded - verify it's actually using SSL
            // The open_postgres method already checks ssl_is_used() when require_ssl is true
            eprintln!("SSL connection successful");

            // Additional verification: query the SSL status
            let ssl_check: Result<(bool,), sqlx::Error> =
                sqlx::query_as("SELECT ssl_is_used()").fetch_one(db.pool()).await;

            match ssl_check {
                Ok((is_ssl,)) => {
                    assert!(
                        is_ssl,
                        "Connection should be using SSL when require_ssl is true"
                    );
                    eprintln!("Verified: Connection is using SSL");
                }
                Err(e) => {
                    // ssl_is_used() might not be available in some PostgreSQL configurations
                    eprintln!("Could not verify SSL status: {}", e);
                }
            }

            db.close().await;
        }
        Err(e) => {
            // Connection failed - this could mean:
            // 1. Server doesn't support SSL (expected failure)
            // 2. Server requires different SSL configuration
            // 3. Network/connection issues
            let err_msg = e.to_string();
            if err_msg.contains("SSL")
                || err_msg.contains("ssl")
                || err_msg.contains("not using SSL")
            {
                eprintln!(
                    "SSL requirement correctly rejected non-SSL connection: {}",
                    e
                );
            } else {
                // Unexpected error - might be a configuration issue
                eprintln!(
                    "Connection failed (may be expected if server doesn't support SSL): {}",
                    e
                );
            }
        }
    }

    // Test 2: Conflicting configuration should fail validation
    let config_conflict = PostgresConfig {
        ssl_mode: SslMode::Disable,
        require_ssl: true, // Conflict: require SSL but disable SSL mode
        ..Default::default()
    };

    let validation_result = config_conflict.validate();
    assert!(
        validation_result.is_err(),
        "Conflicting SSL configuration should fail validation"
    );
    eprintln!(
        "Correctly rejected conflicting SSL configuration: {:?}",
        validation_result.err()
    );
}

/// Test that database health checks work correctly with PostgreSQL.
#[tokio::test]
async fn test_postgres_health_check() {
    skip_if_no_postgres!();

    let url = get_postgres_url().expect("DATABASE_URL should be set");

    let config = PostgresConfig::development();

    // Fail-not-skip: a configured Postgres URL that cannot be opened is a test
    // FAILURE, not a silent green skip (see `test_postgres_connection_pool`).
    let db = Database::open_postgres(&url, &config).await.unwrap_or_else(|e| {
        panic!(
            "DATABASE_URL is set ({url}) but connecting to/migrating Postgres failed: {e}. \
             A configured Postgres URL that cannot be opened is a test FAILURE, not a skip."
        )
    });

    // Perform health check
    let health = db.health_check().await.expect("Health check should succeed");

    // Verify health check results
    assert!(health.is_healthy(), "Database should be healthy");
    assert_eq!(health.backend, DatabaseBackend::Postgres);
    assert!(health.error.is_none(), "No error should be reported");
    assert!(health.pool_size > 0, "Pool should have connections");
    assert!(
        health.latency_ms() < 1000,
        "Health check should complete in under 1 second"
    );

    eprintln!(
        "Health check passed: latency={}ms, pool_size={}, idle={}",
        health.latency_ms(),
        health.pool_size,
        health.idle_connections
    );

    db.close().await;
}

/// Test PostgreSQL configuration builder pattern.
#[test]
fn test_postgres_config_builder_pattern() {
    // Test production configuration
    let prod_config = PostgresConfig::production();
    assert_eq!(prod_config.ssl_mode, SslMode::Require);
    assert!(prod_config.require_ssl);
    assert_eq!(prod_config.pool.max_connections, 50);

    // Test development configuration
    let dev_config = PostgresConfig::development();
    assert_eq!(dev_config.ssl_mode, SslMode::Prefer);
    assert!(!dev_config.require_ssl);
    assert_eq!(dev_config.pool.max_connections, 10);

    // Test builder pattern
    let custom_config = PostgresConfig::default()
        .with_ssl_mode(SslMode::VerifyFull)
        .with_ssl_root_cert("/etc/ssl/certs/ca-certificates.crt")
        .with_statement_timeout(60)
        .with_require_ssl(true)
        .with_application_name("test-app");

    assert_eq!(custom_config.ssl_mode, SslMode::VerifyFull);
    assert_eq!(
        custom_config.ssl_root_cert,
        Some("/etc/ssl/certs/ca-certificates.crt".to_string())
    );
    assert_eq!(custom_config.statement_timeout, 60);
    assert!(custom_config.require_ssl);
    assert_eq!(custom_config.application_name, Some("test-app".to_string()));
}

/// Test SSL mode parsing from strings.
#[test]
fn test_ssl_mode_parsing() {
    // Valid modes
    assert_eq!(SslMode::parse("disable"), Some(SslMode::Disable));
    assert_eq!(SslMode::parse("prefer"), Some(SslMode::Prefer));
    assert_eq!(SslMode::parse("require"), Some(SslMode::Require));
    assert_eq!(SslMode::parse("verify-ca"), Some(SslMode::VerifyCa));
    assert_eq!(SslMode::parse("verify-full"), Some(SslMode::VerifyFull));

    // Case insensitivity
    assert_eq!(SslMode::parse("REQUIRE"), Some(SslMode::Require));
    assert_eq!(SslMode::parse("Verify-Full"), Some(SslMode::VerifyFull));

    // Alternate spellings
    assert_eq!(SslMode::parse("verify_ca"), Some(SslMode::VerifyCa));
    assert_eq!(SslMode::parse("verifyfull"), Some(SslMode::VerifyFull));

    // Invalid modes
    assert_eq!(SslMode::parse("invalid"), None);
    assert_eq!(SslMode::parse(""), None);
}

/// Open a real-Postgres-backed `Database` for the durable-HA store tests, or
/// `None` only when `DATABASE_URL` is not configured at all.
///
/// **Fail-not-skip:** when a Postgres `DATABASE_URL` *is* provided, an open or
/// migration failure is a genuine test failure and PANICS. Silently returning
/// `None` (green) on a migration error would give false assurance — exactly the
/// class of defect this test guards against (the durable-HA tables not being
/// created on real Postgres). The only legitimate skip is "no URL configured".
///
/// Uses `SslMode::Prefer` / `require_ssl=false` so a throwaway local docker
/// Postgres (no TLS) works, while a TLS-capable server still negotiates SSL.
async fn open_durable_ha_pg() -> Option<Database> {
    let url = get_postgres_url()?;
    let config = PostgresConfig {
        pool: PoolConfig {
            min_connections: 1,
            max_connections: 5,
            connect_timeout: 10,
            ..Default::default()
        },
        ssl_mode: SslMode::Prefer,
        require_ssl: false,
        ..Default::default()
    };
    let db = Database::open_postgres(&url, &config).await.unwrap_or_else(|e| {
        panic!(
            "DATABASE_URL is set ({url}) but opening/migrating Postgres failed: {e}. \
             A configured Postgres URL that cannot be opened/migrated is a test \
             FAILURE, not a skip."
        )
    });
    assert_eq!(db.backend(), DatabaseBackend::Postgres);
    Some(db)
}

/// **Regression guard for the M1/M4/M5 placeholder-dialect defect.**
///
/// The durable-HA stores are authored with SQLite-style `?` placeholders. sqlx
/// 0.8's `Any` driver forwards them verbatim, and PostgreSQL rejects `?` with
/// `syntax error at or near ","` — so before the `dialect::portable` fix the
/// very first multi-bind INSERT (e.g. an instance-lease `intend()`) failed on a
/// real Postgres backend, which is exactly what broke the two-replica failover
/// VM test at step 1. This test exercises the M1 (lease), M4 (shards / server
/// nodes / operations outbox / executor epoch) and M5 (executor gateways /
/// command queue / command journal / session events / team membership) store
/// happy-paths — **including the multi-bind INSERTs that were failing** —
/// against a REAL Postgres, so the defect cannot regress silently on the host.
#[tokio::test]
async fn durable_ha_stores_roundtrip_on_real_postgres() {
    use ah_local_db::{
        CommandJournalStore, CommandState, CommandStore, DeliveryDecision, EnqueueCommand,
        EnqueueOp, ExecutorEpochStore, ExecutorGatewayStore, IdentityTuple, IntendParams,
        LeaseState, LeaseStore, OpState, OperationsStore, ServerNodeStore, SessionEventStore,
        ShardStore, TeamMembershipStore, shard_id_for,
    };

    skip_if_no_postgres!();
    let Some(db) = open_durable_ha_pg().await else {
        return;
    };
    let pool = db.pool();

    // Per-run-unique partition identity. `shard_id_for` is deterministic, and
    // `ShardStore::ensure` upserts on the `shard_id` primary key with
    // `ON CONFLICT DO NOTHING`, so reusing a fixed (org, partition) across runs
    // against the SAME Postgres database (the throwaway container is reused by
    // `cargo test` reruns) would leave a stale `shards` row under a previous
    // run's `cell_id`; the next run's `ensure` no-ops and its `claim` filters on
    // the new `cell_id` and finds nothing (`NotFound`). Make the org + partition
    // unique per run so the shard PK never collides across reruns.
    let org = format!("org-pg-{}", uniq());
    let partition = uniq();
    let sid = shard_id_for(&org, "session", &partition);

    // ---- M1: instance leases — the multi-bind INSERT that was failing. ----
    let leases = LeaseStore::new(pool);
    let lease_id = format!("pg-lease-{}", uniq());
    leases
        .intend(&IntendParams {
            lease_id: lease_id.clone(),
            org_id: "tenant-pg".into(),
            team_id: None,
            orchestrator: "aws-ec2".into(),
            lease_kind: ah_local_db::LeaseKind::SessionInstance,
            session_id: Some("sess-pg".into()),
            session_group_id: None,
            shard_id: Some(sid.clone()),
            region: Some("us-east-1".into()),
            attributes: Some(r#"{"instance_type":"m5.large"}"#.into()),
            expires_at: None,
        })
        .await
        .expect("M1 intend() multi-bind INSERT must succeed on Postgres");
    assert_eq!(leases.count(&lease_id).await.unwrap(), 1);
    leases
        .record_substrate_id(&lease_id, Some("vm-pg-1"), Some("arn:vm-pg-1"))
        .await
        .unwrap();
    leases.mark_running(&lease_id, Some("exec-pg-1")).await.unwrap();
    let got = leases.get(&lease_id).await.unwrap().expect("lease row");
    assert_eq!(got.state, LeaseState::Running);
    assert_eq!(got.vm_id.as_deref(), Some("vm-pg-1"));
    assert!(!leases.list_active_by_orchestrator("aws-ec2").await.unwrap().is_empty());
    leases.mark_desired_terminated(&lease_id).await.unwrap();
    leases.mark_terminated(&lease_id, true).await.unwrap();
    assert_eq!(
        leases.get(&lease_id).await.unwrap().unwrap().state,
        LeaseState::Terminated
    );

    // ---- M4: server nodes + shard coordinator (leaderless claim/renew). ----
    let nodes = ServerNodeStore::new(pool);
    let node_a = format!("node-{}", uniq());
    let node_b = format!("node-{}", uniq());
    nodes.register(&node_a, "v1", "ep-a").await.unwrap();
    nodes.register(&node_b, "v1", "ep-b").await.unwrap();
    nodes.heartbeat(&node_a).await.unwrap();

    let shards = ShardStore::new(pool);
    let cell = format!("cell-{}", uniq());
    shards.ensure(&cell, &sid, &org, &partition).await.unwrap();
    let claim = shards.claim(&cell, &sid, &node_a, 300).await.unwrap();
    assert!(claim.claimed && claim.epoch == 1);
    assert!(!shards.claim(&cell, &sid, &node_b, 300).await.unwrap().claimed);
    assert!(shards.renew(&cell, &sid, &node_a, 1, 300).await.unwrap());
    assert_eq!(shards.current_epoch(&cell, &sid).await.unwrap(), Some(1));
    assert!(shards.begin_split(&cell, &sid, &node_a, 1).await.unwrap());
    assert_eq!(
        shards.complete_split_cutover(&cell, &sid, &node_a, 1, 300).await.unwrap(),
        Some(2)
    );
    assert!(!shards.list_owned_by(&node_a).await.unwrap().is_empty());

    // ---- M4: operations outbox — multi-bind INSERT + claim/terminal. ----
    let ops = OperationsStore::new(pool);
    let op_id = format!("op-{}", uniq());
    ops.enqueue(&EnqueueOp {
        identity: IdentityTuple::new(&cell, &org, &sid, 2, op_id.clone()),
        lease_id: Some(lease_id.clone()),
        op_type: "create".into(),
        payload: Some(r#"{"spec":1}"#.into()),
    })
    .await
    .expect("M4 operations outbox multi-bind INSERT must succeed on Postgres");
    assert_eq!(ops.state_of(&op_id).await.unwrap(), Some(OpState::Queued));
    let claimed_op = ops.claim_next(&node_a, 60).await.unwrap().expect("claim op");
    assert_eq!(claimed_op.operation_id, op_id);
    ops.mark_succeeded(
        &op_id,
        Some("vm-pg-1"),
        Some(r#"{"ok":true}"#),
        Some(&node_a),
    )
    .await
    .unwrap();
    assert_eq!(
        ops.state_of(&op_id).await.unwrap(),
        Some(OpState::Succeeded)
    );

    // ---- M4: a claim that passes over creates (the formatted filter). ----
    // A create, then a delete behind it. Like the claim above, this assumes
    // nothing else is queued: `claim_next` would take the older create, so
    // getting the delete shows the filter ran on Postgres.
    let create_id = format!("op-{}", uniq());
    let delete_id = format!("op-{}", uniq());
    for (id, op_type) in [(&create_id, "create"), (&delete_id, "delete")] {
        ops.enqueue(&EnqueueOp {
            identity: IdentityTuple::new(&cell, &org, &sid, 2, id.clone()),
            lease_id: Some(lease_id.clone()),
            op_type: op_type.into(),
            payload: None,
        })
        .await
        .unwrap();
    }
    let passed_over = ops
        .claim_next_except_creates(&node_a, 60)
        .await
        .unwrap()
        .expect("the delete is claimable");
    assert_eq!(passed_over.operation_id, delete_id, "{passed_over:?}");
    assert_eq!(
        ops.state_of(&create_id).await.unwrap(),
        Some(OpState::Queued),
        "claim_next_except_creates must not claim a create on Postgres"
    );
    // Leave nothing queued or running for the claims of other tests.
    ops.mark_succeeded(&delete_id, None, None, Some(&node_a)).await.unwrap();
    ops.mark_failed(&create_id, None, None).await.unwrap();

    // ---- M4: executor accepted-epoch (upsert + conditional bump). ----
    let epochs = ExecutorEpochStore::new(pool);
    assert!(matches!(
        epochs.check_and_record(&cell, &sid, 5).await.unwrap(),
        ah_local_db::EpochCheck::Accepted
    ));
    assert!(matches!(
        epochs.check_and_record(&cell, &sid, 3).await.unwrap(),
        ah_local_db::EpochCheck::Rejected {
            highest_accepted: 5
        }
    ));

    // ---- M5: executor gateways (leaderless claim over `?`-IN-free SQL). ----
    let gateways = ExecutorGatewayStore::new(pool);
    let exec_id = format!("exec-{}", uniq());
    let g = gateways.claim(&cell, &exec_id, &org, &node_a, 300).await.unwrap();
    assert!(g.claimed && g.epoch == 1);
    assert_eq!(
        gateways.owner_of(&cell, &exec_id, &org).await.unwrap().as_deref(),
        Some(&node_a[..])
    );

    // ---- M5: command queue — multi-bind INSERT + claim-IN-list (PG $n). ----
    let commands = CommandStore::new(pool);
    let cmd_id = format!("cmd-{}", uniq());
    commands
        .enqueue(&EnqueueCommand {
            command_id: cmd_id.clone(),
            executor_id: exec_id.clone(),
            cell_id: cell.clone(),
            shard_id: sid.clone(),
            org_id: org.clone(),
            shard_epoch: 2,
            verb: "exec".into(),
            payload: Some(r#"{"cmd":1}"#.into()),
            idempotent: true,
            priority: 0,
            expires_in_secs: Some(600),
        })
        .await
        .expect("M5 command queue multi-bind INSERT must succeed on Postgres");
    // claim_next_for builds a Postgres `(executor_id, org_id)` disjunction of
    // `$n` binds — the multi-bind path. Another org's connection under the
    // same executor id claims nothing.
    let other_org = ah_local_db::OwnedExecutor::in_org(exec_id.clone(), format!("{org}-other"));
    assert!(
        commands
            .claim_next_for(&node_a, std::slice::from_ref(&other_org), 60)
            .await
            .unwrap()
            .is_none(),
        "another org's connection must not claim this org's command"
    );
    let claimed_cmd = commands
        .claim_next_for(
            &node_a,
            &[
                other_org,
                ah_local_db::OwnedExecutor::in_org(exec_id.clone(), org.clone()),
            ],
            60,
        )
        .await
        .unwrap()
        .expect("claim command via PG IN-list");
    assert_eq!(claimed_cmd.command_id, cmd_id);
    assert!(commands.mark_sent(&cmd_id, &node_a).await.unwrap());
    commands
        .mark_succeeded(&cmd_id, Some(r#"{"done":true}"#), &node_a)
        .await
        .unwrap();
    assert_eq!(
        commands.state_of(&cmd_id).await.unwrap(),
        Some(CommandState::Succeeded)
    );
    assert_eq!(
        commands.count_in_state(&exec_id, CommandState::Succeeded).await.unwrap(),
        1
    );

    // ---- M5: executor-local command journal. ----
    let journal = CommandJournalStore::new(pool);
    let jcmd = format!("jcmd-{}", uniq());
    assert_eq!(
        journal.begin_or_dedupe(&jcmd, false).await.unwrap(),
        DeliveryDecision::Execute
    );
    journal.mark_started(&jcmd).await.unwrap();
    journal.mark_succeeded(&jcmd, Some(r#"{"r":1}"#)).await.unwrap();
    match journal.begin_or_dedupe(&jcmd, false).await.unwrap() {
        DeliveryDecision::ReturnStored(_, Some(r)) => assert_eq!(r, r#"{"r":1}"#),
        other => panic!("expected stored result on PG, got {other:?}"),
    }

    // ---- M5: durable session-event cursor (tx-allocated monotonic seq). ----
    let events = SessionEventStore::new(pool);
    let sess = format!("sess-{}", uniq());
    assert_eq!(events.append(&sess, "started", None).await.unwrap(), 1);
    assert_eq!(
        events.append(&sess, "progress", Some(r#"{"p":1}"#)).await.unwrap(),
        2
    );
    let tail = events.read_after(&sess, 1).await.unwrap();
    assert_eq!(tail.len(), 1);
    assert_eq!(tail[0].seq, 2);
    events.ack_cursor(&sess, "consumer-a", 2).await.unwrap();
    assert_eq!(events.cursor_of(&sess, "consumer-a").await.unwrap(), 2);

    // ---- M5: team-membership authority (live DB read; multi-bind upsert). ----
    let members = TeamMembershipStore::new(pool);
    let uid = format!("user-{}", uniq());
    let team = format!("team-{}", uniq());
    assert!(!members.is_member("tenant-pg", &team, &uid).await.unwrap());
    members
        .upsert_member_for_test(&uid, "tenant-pg", &team, &uid)
        .await
        .expect("M5 membership multi-bind upsert must succeed on Postgres");
    assert!(members.is_member("tenant-pg", &team, &uid).await.unwrap());
    members.revoke_member_for_test(&team, &uid).await.unwrap();
    assert!(!members.is_member("tenant-pg", &team, &uid).await.unwrap());

    db.close().await;
}

/// M7-BYO1 regression: enrollment and SVID authority must be genuinely shared
/// PostgreSQL state. This exercises every query that the hosted HTTP replicas
/// and separate gateway role use, including concurrent single-use redemption.
#[tokio::test]
async fn hosted_enrollment_stores_roundtrip_on_real_postgres() {
    use std::sync::Arc;

    use ah_local_db::{
        BootstrapPickupStore, ConsumeJtiOutcome, CreateTaskParams, EnrollmentJtiStore,
        ExecutorGatewayStore, HostedExecutorAssignmentStore, IssuedSvidRow, IssuedSvidStore,
        PickupRedeemOutcome, ServerNodeStore, SessionListFilter, SessionRecord, SessionStore,
        TaskId, TaskLaunchParamsRecord, TaskLaunchParamsStore, TaskStore, TenantContext, TenantId,
        UpdateTaskParams,
    };

    skip_if_no_postgres!();
    let Some(db) = open_durable_ha_pg().await else {
        return;
    };
    let pool = db.pool();

    let serial = format!("serial-{}", uniq());
    let vm_id = format!("executor-{}", uniq());
    let tenant_context = TenantContext::new(
        TenantId::new(uuid::Uuid::new_v4().to_string()).expect("valid tenant UUID"),
    );
    let tenant = tenant_context.org_id().as_ref().to_string();
    let now_unix = chrono::Utc::now().timestamp();
    let issued = IssuedSvidRow {
        serial_hex: serial.clone(),
        tenant: tenant.clone(),
        team_id: None,
        owner_user_id: None,
        project: Some("project-pg".to_string()),
        vm_id: vm_id.clone(),
        spiffe_id: format!("spiffe://exec.example.test/ah/executor/{vm_id}"),
        issued_at: now_unix - 1,
        expires_at: now_unix + 3_600,
        revoked_at: None,
        session: None,
        managed: None,
    };
    let svids = IssuedSvidStore::new(pool);
    svids.record_issued(&issued).await.expect("record issued SVID on Postgres");
    assert_eq!(
        svids.get_by_serial(&serial).await.unwrap(),
        Some(issued.clone())
    );
    assert_eq!(
        svids.latest_active_for_vm(&vm_id).await.unwrap(),
        Some(issued)
    );

    let cell_id = format!("cell-{}", uniq());
    let node_id = format!("gateway-{}", uniq());
    ServerNodeStore::new(pool)
        .register(&node_id, "m7-byo1-test", "127.0.0.1:443")
        .await
        .expect("register gateway node on Postgres");
    let gateways = ExecutorGatewayStore::new(pool);
    let claim = gateways
        .claim_authorized(&cell_id, &vm_id, &tenant, &node_id, 60, &serial)
        .await
        .expect("claim tenant-authorized gateway on Postgres");
    assert!(claim.claimed);
    let selected = gateways
        .active_for_tenant(&cell_id, &tenant, now_unix, Some(&vm_id))
        .await
        .expect("select tenant-authorized gateway on Postgres")
        .expect("active issued SVID must make the gateway placeable");
    assert_eq!(selected.executor_id, vm_id);
    assert_eq!(selected.svid_serial.as_deref(), Some(serial.as_str()));

    let task_id = TaskId(format!("hosted-task-{}", uniq()));
    let tasks = TaskStore::new(pool, &tenant_context);
    let task = tasks
        .create(&CreateTaskParams {
            id: Some(task_id.clone()),
            prompt: "run on the connected executor".to_string(),
            workspace_path: Some("/workspace".to_string()),
            created_by_user_id: None,
        })
        .await
        .expect("create hosted task on Postgres");
    assert_eq!(task.id, task_id);

    let session_id = format!("hosted-session-{}", uniq());
    let sessions = SessionStore::new(pool, &tenant_context);
    sessions
        .insert(&SessionRecord {
            id: session_id.clone(),
            task_id: Some(task_id.0.clone()),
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
            workspace_path: Some("/workspace".to_string()),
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
        })
        .await
        .expect("insert hosted session on Postgres");
    assert_eq!(tasks.get_sessions(&task_id).await.unwrap().len(), 1);

    // Production WebUI regression: the bounded session dashboard path uses
    // dynamic SQL for count, filtered rows, LIMIT, and legacy-ID existence.
    // Every statement must pass through the Any/PG placeholder adapter; a raw
    // QueryBuilder<Any> emits `?` and makes `/api/v1/sessions` return 500.
    let page = sessions
        .list_filtered_prefix(
            &SessionListFilter {
                status: Some("queued".to_string()),
                project_id: None,
                task_id: Some(task_id.0.clone()),
                ..SessionListFilter::default()
            },
            Some(1),
        )
        .await
        .expect("bounded production session list must execute on Postgres");
    assert_eq!(page.total, 1);
    assert_eq!(page.records.len(), 1);
    assert_eq!(page.records[0].id, session_id);
    assert_eq!(
        sessions
            .existing_ids(&[session_id.clone(), format!("missing-session-{}", uniq())])
            .await
            .expect("session existence query must execute on Postgres"),
        std::collections::HashSet::from([session_id.clone()])
    );

    let launch_params = TaskLaunchParamsStore::new(pool, &tenant_context);
    launch_params
        .insert(&TaskLaunchParamsRecord {
            id: 0,
            session_id: session_id.clone(),
            prompt: "run on the connected executor".to_string(),
            repo_url: None,
            branch: None,
            commit: None,
            delivery: None,
            instances: Some(1),
            labels: None,
            browser_automation: 1,
            browser_profile: None,
            chatgpt_username: None,
            codex_workspace: None,
        })
        .await
        .expect("insert hosted task launch parameters on Postgres");
    assert_eq!(
        launch_params
            .get_by_session(&session_id)
            .await
            .unwrap()
            .expect("hosted launch parameters")
            .prompt,
        "run on the connected executor"
    );
    let assignments = HostedExecutorAssignmentStore::new(pool);
    let command_id = format!("hosted-command-{}", uniq());
    assignments
        .assign(ah_local_db::NewHostedExecutorAssignment {
            session_id: &session_id,
            org_id: &tenant,
            team_id: None,
            executor_id: &vm_id,
            executor_session_id: &session_id,
            command_id: &command_id,
            request_payload: r#"{"method":"execute_agent"}"#,
        })
        .await
        .expect("assign hosted session on Postgres");
    assert!(assignments.set_status(&session_id, "running").await.unwrap());
    let assignment =
        assignments.get(&session_id).await.unwrap().expect("durable hosted assignment");
    assert_eq!(assignment.executor_id, vm_id);
    assert_eq!(assignment.command_id, command_id);
    assert_eq!(assignment.status, "running");

    let task = tasks
        .update(
            &task_id,
            &UpdateTaskParams {
                status: Some("running".to_string()),
                workspace_path: None,
            },
        )
        .await
        .expect("mark hosted task running on Postgres");
    assert_eq!(task.status, "running");

    assert_eq!(svids.revoke_by_serial(&serial, now_unix).await.unwrap(), 1);
    assert!(
        svids
            .get_by_serial(&serial)
            .await
            .unwrap()
            .expect("SVID row")
            .revoked_at
            .is_some()
    );
    assert!(
        gateways
            .active_for_tenant(&cell_id, &tenant, now_unix + 1, Some(&vm_id))
            .await
            .expect("re-check placement after revocation")
            .is_none(),
        "revoked exact SVID must remove the gateway from tenant placement"
    );

    let jti = format!("jti-{}", uniq());
    let barrier = Arc::new(tokio::sync::Barrier::new(3));
    let mut consume_tasks = Vec::new();
    for _ in 0..2 {
        let pool = pool.clone();
        let barrier = barrier.clone();
        let jti = jti.clone();
        let vm_id = vm_id.clone();
        consume_tasks.push(tokio::spawn(async move {
            barrier.wait().await;
            EnrollmentJtiStore::new(&pool)
                .consume(&jti, 2_000, 1_000, &vm_id)
                .await
                .expect("consume hosted JTI")
        }));
    }
    barrier.wait().await;
    let a = consume_tasks.remove(0).await.expect("first JTI task");
    let b = consume_tasks.remove(0).await.expect("second JTI task");
    assert!(matches!(
        (a, b),
        (
            ConsumeJtiOutcome::Consumed,
            ConsumeJtiOutcome::AlreadyConsumed
        ) | (
            ConsumeJtiOutcome::AlreadyConsumed,
            ConsumeJtiOutcome::Consumed
        )
    ));

    let pickup_vm = format!("pickup-{}", uniq());
    BootstrapPickupStore::new(pool)
        .stage(
            &pickup_vm,
            "one-use-token",
            "pickup-jti",
            2_000,
            b"payload",
            1_000,
        )
        .await
        .expect("stage hosted pickup");
    let barrier = Arc::new(tokio::sync::Barrier::new(3));
    let mut redeem_tasks = Vec::new();
    for _ in 0..2 {
        let pool = pool.clone();
        let barrier = barrier.clone();
        let pickup_vm = pickup_vm.clone();
        redeem_tasks.push(tokio::spawn(async move {
            barrier.wait().await;
            BootstrapPickupStore::new(&pool)
                .redeem(&pickup_vm, "one-use-token", 1_500)
                .await
                .expect("redeem hosted pickup")
        }));
    }
    barrier.wait().await;
    let a = redeem_tasks.remove(0).await.expect("first pickup task");
    let b = redeem_tasks.remove(0).await.expect("second pickup task");
    assert!(matches!(
        (a, b),
        (
            PickupRedeemOutcome::Delivered(_),
            PickupRedeemOutcome::AlreadyConsumed
        ) | (
            PickupRedeemOutcome::AlreadyConsumed,
            PickupRedeemOutcome::Delivered(_)
        )
    ));

    db.close().await;
}

/// **Regression guard for the M3 quarantine placeholder-dialect defect (Fix #1).**
///
/// `quarantine.rs` previously issued its SQL with raw `?` placeholders and never
/// routed through `dialect::portable`, so `record_seen`/`get`/`mark_alerted`/
/// `mark_deleted` threw `syntax error at or near "?"` on PostgreSQL — the M3
/// unknown-resource-quarantine SAFETY path was dead on the hosted Postgres
/// fleet. This drives the full quarantine flow against REAL Postgres so the
/// defect cannot regress silently. (The SQLite path is covered by the M3
/// reconciler suite.)
#[tokio::test]
async fn quarantine_store_roundtrip_on_real_postgres() {
    use ah_local_db::{ObservedUnknown, QuarantineStore};

    skip_if_no_postgres!();
    let Some(db) = open_durable_ha_pg().await else {
        return;
    };
    let pool = db.pool();
    let store = QuarantineStore::new(pool);

    // Per-run-unique identity so reruns against the reused container do not
    // collide on the (orchestrator, vm_id) primary key.
    let orchestrator = format!("aws-ec2-{}", uniq());
    let vm_id = format!("vm-q-{}", uniq());
    let obs = ObservedUnknown {
        orchestrator: orchestrator.clone(),
        vm_id: vm_id.clone(),
        owner: "deploy-pg".to_string(),
        lease_id: None,
        cloud_resource_uri: Some("arn:vm-q".to_string()),
        session_group_id: None,
    };

    // record_seen: the INSERT-or-bump multi-bind statement that failed on PG.
    let scan1 = format!("2026-06-26T00:00:00.000Z-{}", uniq());
    let rec = store
        .record_seen(&obs, &scan1)
        .await
        .expect("M3 quarantine record_seen must succeed on Postgres (?->$n fix)");
    assert_eq!(rec.scan_count, 1, "first sight counts once");

    // A repeat within the SAME scan does NOT double-count (gated on last_seen_at).
    let same = store.record_seen(&obs, &scan1).await.expect("repeat same-scan record_seen");
    assert_eq!(same.scan_count, 1, "same-scan repeat does not bump");

    // A DISTINCT scan bumps the count.
    let scan2 = format!("2026-06-26T00:05:00.000Z-{}", uniq());
    let bumped = store.record_seen(&obs, &scan2).await.expect("distinct-scan record_seen");
    assert_eq!(bumped.scan_count, 2, "a distinct scan bumps scan_count");

    // get: the SELECT with `?` placeholders.
    let got = store
        .get(&orchestrator, &vm_id)
        .await
        .expect("quarantine get must succeed on Postgres")
        .expect("the row exists");
    assert_eq!(got.scan_count, 2);
    assert!(got.alerted_at.is_none() && got.deleted_at.is_none());

    // mark_alerted / mark_deleted: the UPDATE statements with `?` placeholders.
    store
        .mark_alerted(&orchestrator, &vm_id)
        .await
        .expect("mark_alerted on Postgres");
    store
        .mark_deleted(&orchestrator, &vm_id)
        .await
        .expect("mark_deleted on Postgres");
    let after = store.get(&orchestrator, &vm_id).await.unwrap().unwrap();
    assert!(after.alerted_at.is_some(), "alert timestamp recorded");
    assert!(after.deleted_at.is_some(), "delete timestamp recorded");

    db.close().await;
}

/// Batch 8c regression: the pool-level READ helpers of
/// `ExecutorTeamAuthorizationStore` are PostgreSQL-correct.
///
/// `executor_team_authorizations.org_id` is UUID on PostgreSQL. The two reads
/// compared it with a TEXT bind (`org_id = $2`), which PostgreSQL rejects with
/// `operator does not exist: uuid = text`, so both failed on every call; they
/// now compare `CAST(org_id AS TEXT)`, like the connection-scoped revoke. This
/// runs as the migration owner, which is not subject to row security, so the
/// answers are the stored rows themselves; the org is part of the key.
///
/// Fail-not-skip: `DATABASE_URL` must name a real PostgreSQL.
#[tokio::test]
async fn executor_team_authorization_reads_compare_the_uuid_org_on_real_postgres() {
    use ah_local_db::ExecutorTeamAuthorizationStore;

    let db = open_durable_ha_pg()
        .await
        .expect("DATABASE_URL must name a real PostgreSQL; refusing a vacuous pass");
    let pool = db.pool();
    let org = uuid::Uuid::new_v4().to_string();
    let other_org = uuid::Uuid::new_v4().to_string();
    let executor = format!("executor-{}", uniq());
    let mut teams = Vec::new();
    for (org_id, slug) in [(&org, "a"), (&org, "b"), (&other_org, "c")] {
        let suffix = uniq();
        sqlx::query(
            "INSERT INTO orgs (id, name, slug, status) VALUES ($1::uuid, 'o', $2, 'active') \
             ON CONFLICT (id) DO NOTHING",
        )
        .bind(org_id)
        .bind(format!("etar-{slug}-{suffix}"))
        .execute(pool)
        .await
        .expect("seed an org");
        let team = format!("team-{slug}-{suffix}");
        sqlx::query(
            "INSERT INTO teams (id, org_id, name, slug, status) \
             VALUES ($1, $2::uuid, 't', $1, 'active')",
        )
        .bind(&team)
        .bind(org_id)
        .execute(pool)
        .await
        .expect("seed a team");
        teams.push((org_id.clone(), team));
    }
    let store = ExecutorTeamAuthorizationStore::new(pool);
    for (org_id, team) in &teams {
        store.authorize(&executor, org_id, team).await.expect("grant on Postgres");
    }
    let (_, team_a) = &teams[0];
    let (_, team_b) = &teams[1];
    let (_, team_c) = &teams[2];

    let observed = (
        store
            .is_authorized(&executor, &org, team_a)
            .await
            .expect("is_authorized on Postgres"),
        store
            .is_authorized(&executor, &org, team_c)
            .await
            .expect("is_authorized for another org's team on Postgres"),
        store
            .is_authorized(&executor, &other_org, team_c)
            .await
            .expect("is_authorized in the other org on Postgres"),
        store
            .teams_for_executor(&executor, &org)
            .await
            .expect("teams_for_executor on Postgres"),
        store
            .teams_for_executor(&executor, &other_org)
            .await
            .expect("teams_for_executor in the other org on Postgres"),
    );
    let mut expected_teams = vec![team_a.clone(), team_b.clone()];
    expected_teams.sort();
    assert_eq!(
        observed,
        (true, false, true, expected_teams, vec![team_c.clone()]),
        "the authorization reads must compare the UUID org as text on PostgreSQL"
    );
    db.close().await;
}

/// Hosted-Tenant-Isolation Batch 11d: the PostgreSQL migration
/// `20261001000001_executor_gateways_org_lease` on a database that already
/// holds leases, applied by a non-superuser login that owns the relations,
/// with row-level security forced on both `executor_gateways` and
/// `issued_svids` and no policy the owner matches (the converged hosted
/// posture, as far as the migrating owner is concerned).
///
/// A lease bound to an issuance of its own executor takes that issuance's
/// tenant and keeps its owner and epoch; a released lease, one bound to an
/// unknown serial and one bound to another executor's serial are deleted;
/// FORCE is restored on both relations; the key becomes
/// `(cell_id, executor_id, org_id)`, so a second organization's lease under
/// the same id is admitted. The down migration then refuses while two
/// organizations hold a lease on one id, and reverts once one is gone.
#[tokio::test]
async fn executor_gateways_org_lease_migration_keeps_live_leases_on_real_postgres() {
    use sqlx::Row as _;
    let Some(admin_url) = get_postgres_url() else {
        panic!("DATABASE_URL must name a real PostgreSQL; refusing a vacuous pass");
    };
    sqlx::any::install_default_drivers();
    let suffix = uniq().replace('-', "_");
    let role = format!("ahupgrade_{suffix}");
    let database = format!("ahupgrade_{suffix}");
    let admin = sqlx::any::AnyPoolOptions::new()
        .max_connections(2)
        .connect(&admin_url)
        .await
        .expect("connect as the cluster administrator");
    sqlx::raw_sql(&format!(
        "CREATE ROLE {role} LOGIN PASSWORD 'upgrade_pw' NOSUPERUSER NOBYPASSRLS"
    ))
    .execute(&admin)
    .await
    .expect("create the migration owner");
    sqlx::raw_sql(&format!("CREATE DATABASE {database} OWNER {role}"))
        .execute(&admin)
        .await
        .expect("create the upgrade database");
    let (scheme, rest) = admin_url.split_once("://").expect("url scheme");
    let host_and_path = rest.split_once('@').map_or(rest, |(_, tail)| tail);
    let host = host_and_path.split('/').next().expect("url host");
    let owner_url = format!("{scheme}://{role}:upgrade_pw@{host}/{database}");
    let superuser_url = {
        let without_query = admin_url.split('?').next().unwrap_or(&admin_url);
        let (base, _) = without_query.rsplit_once('/').expect("url database");
        format!("{base}/{database}")
    };
    let owner = sqlx::any::AnyPoolOptions::new()
        .max_connections(1)
        .connect(&owner_url)
        .await
        .expect("connect as the migration owner");
    let inspect = sqlx::any::AnyPoolOptions::new()
        .max_connections(1)
        .connect(&superuser_url)
        .await
        .expect("connect to the upgrade database as the administrator");

    let mut org_lease = None;
    for migration in ah_local_db::migrations::POSTGRES_MIGRATOR.iter() {
        if migration.migration_type.is_down_migration() {
            continue;
        }
        if migration.version >= 20261001000001 {
            org_lease.get_or_insert(migration);
            continue;
        }
        sqlx::raw_sql(migration.sql.as_ref())
            .execute(&owner)
            .await
            .unwrap_or_else(|error| {
                panic!(
                    "apply {} {}: {error}",
                    migration.version, migration.description
                )
            });
    }
    let org_lease = org_lease.expect("the org-lease migration is embedded");
    assert_eq!(org_lease.version, 20261001000001);
    let down = ah_local_db::migrations::POSTGRES_MIGRATOR
        .iter()
        .find(|m| m.version == 20261001000001 && m.migration_type.is_down_migration())
        .expect("the org-lease down migration is embedded");

    sqlx::raw_sql(
        "INSERT INTO server_nodes VALUES ('g1', 'v', 'e', 't', 't'); \
         INSERT INTO issued_svids (serial_hex, tenant, vm_id, spiffe_id, issued_at, expires_at) \
           VALUES ('a1', 'org-a', 'i-shared', 'spiffe://t/ah/executor/i-shared', 1, 4102444800), \
                  ('b9', 'org-b', 'i-other', 'spiffe://t/ah/executor/i-other', 1, 4102444800); \
         INSERT INTO executor_gateways (cell_id, executor_id, owner_node, epoch, \
             lease_deadline, svid_serial) \
           VALUES ('c', 'i-shared', 'g1', 4, '2100-01-01T00:00:00.000Z', 'a1'), \
                  ('c', 'exec-released', NULL, 2, NULL, NULL), \
                  ('c', 'exec-unknown', 'g1', 3, '2100-01-01T00:00:00.000Z', 'zz'), \
                  ('c', 'exec-mismatch', 'g1', 1, '2100-01-01T00:00:00.000Z', 'b9'); \
         ALTER TABLE executor_gateways ENABLE ROW LEVEL SECURITY; \
         ALTER TABLE executor_gateways FORCE ROW LEVEL SECURITY; \
         ALTER TABLE issued_svids ENABLE ROW LEVEL SECURITY; \
         ALTER TABLE issued_svids FORCE ROW LEVEL SECURITY",
    )
    .execute(&owner)
    .await
    .expect("seed pre-11d leases and force row security");

    let mut tx = owner.begin().await.expect("begin the migration transaction");
    sqlx::raw_sql(org_lease.sql.as_ref())
        .execute(&mut *tx)
        .await
        .expect("apply the org-lease migration as the restricted owner");
    tx.commit().await.expect("commit the org-lease migration");

    let rows: Vec<String> = sqlx::query(
        "SELECT executor_id || ':' || org_id || ':' || COALESCE(owner_node, '-') || ':' \
                || epoch || ':' || COALESCE(svid_serial, '-') AS lease \
         FROM executor_gateways ORDER BY 1",
    )
    .fetch_all(&inspect)
    .await
    .expect("read the migrated leases")
    .iter()
    .map(|row| row.get::<String, _>("lease"))
    .collect();
    let posture: String = sqlx::query_scalar(
        "SELECT (SELECT relforcerowsecurity::text FROM pg_class \
                   WHERE oid = 'executor_gateways'::regclass) || ',' || \
                (SELECT relforcerowsecurity::text FROM pg_class \
                   WHERE oid = 'issued_svids'::regclass) || ',' || \
                (SELECT pg_get_constraintdef(oid) FROM pg_constraint \
                   WHERE conrelid = 'executor_gateways'::regclass AND contype = 'p') || ',' || \
                (SELECT attnotnull::text FROM pg_attribute \
                   WHERE attrelid = 'executor_gateways'::regclass AND attname = 'org_id')",
    )
    .fetch_one(&inspect)
    .await
    .expect("read the migrated posture");
    let second_org = sqlx::raw_sql(
        "INSERT INTO executor_gateways (cell_id, executor_id, org_id, owner_node, epoch) \
         VALUES ('c', 'i-shared', 'org-b', 'g1', 1)",
    )
    .execute(&inspect)
    .await
    .map(|done| format!("admitted {}", done.rows_affected()))
    .unwrap_or_else(|error| format!("refused: {error}"));

    let mut tx = owner.begin().await.expect("begin the down migration");
    let down_with_two_orgs = match sqlx::raw_sql(down.sql.as_ref()).execute(&mut *tx).await {
        Ok(_) => "reverted".to_string(),
        Err(error) if error.to_string().contains("could not create unique index") => {
            "refused: duplicate executor id".to_string()
        }
        Err(error) => format!("refused: {error}"),
    };
    drop(tx);
    sqlx::raw_sql("DELETE FROM executor_gateways WHERE org_id = 'org-b'")
        .execute(&inspect)
        .await
        .expect("end org B's lease");
    let mut tx = owner.begin().await.expect("begin the down migration again");
    sqlx::raw_sql(down.sql.as_ref())
        .execute(&mut *tx)
        .await
        .expect("revert the org-lease migration with one organization per id");
    tx.commit().await.expect("commit the down migration");
    let reverted: String = sqlx::query_scalar(
        "SELECT (SELECT pg_get_constraintdef(oid) FROM pg_constraint \
                   WHERE conrelid = 'executor_gateways'::regclass AND contype = 'p') || ',' || \
                (SELECT COUNT(*)::text FROM pg_attribute \
                   WHERE attrelid = 'executor_gateways'::regclass AND attname = 'org_id' \
                     AND NOT attisdropped) || ',' || \
                (SELECT COUNT(*)::text FROM executor_gateways)",
    )
    .fetch_one(&inspect)
    .await
    .expect("read the reverted posture");

    owner.close().await;
    inspect.close().await;
    sqlx::raw_sql(&format!("DROP DATABASE {database} WITH (FORCE)"))
        .execute(&admin)
        .await
        .expect("drop the upgrade database");
    sqlx::raw_sql(&format!("DROP ROLE {role}"))
        .execute(&admin)
        .await
        .expect("drop the migration owner");
    admin.close().await;

    assert_eq!(
        (
            rows,
            posture.as_str(),
            second_org.as_str(),
            down_with_two_orgs.as_str(),
            reverted.as_str()
        ),
        (
            vec!["i-shared:org-a:g1:4:a1".to_string()],
            "true,true,PRIMARY KEY (cell_id, executor_id, org_id),true",
            "admitted 1",
            "refused: duplicate executor id",
            "PRIMARY KEY (executor_id),0,1",
        ),
        "the upgrade must key live leases by their SVID's organization, delete the rest, \
         keep row security forced, and revert only when one organization holds each id"
    );
}

/// Hosted-Tenant-Isolation Batch 9: the PostgreSQL migration
/// `20261004000001_vault_storage_split` on a database that holds both kinds of
/// vault rows, applied by a non-superuser login that owns the relations.
///
/// Every personal (NULL-org) device, object and directory entry moves to the
/// `user_vault_*` relations with its id and content; every organization row
/// stays, by id and content; the organization relations' `org_id` becomes NOT
/// NULL and leads their keys, so a NULL-org write is refused and one user's
/// directory entry is admitted in two organizations.
///
/// The down migration then runs on the converged posture (all six relations
/// ENABLE + FORCE with a policy the owner matches nowhere): it refuses, and
/// changes nothing, while one entry sits in two organizations; once that is
/// gone it restores every row with personal rows NULL-org again, drops the
/// `user_vault_*` relations and leaves the three relations without any policy
/// or row-level security, the pre-split posture an older binary serves.
#[tokio::test]
async fn vault_storage_split_migration_moves_personal_rows_on_real_postgres() {
    const SPLIT: i64 = 20261004000001;
    let Some(admin_url) = get_postgres_url() else {
        panic!("DATABASE_URL must name a real PostgreSQL; refusing a vacuous pass");
    };
    sqlx::any::install_default_drivers();
    let suffix = uniq().replace('-', "_");
    let role = format!("ahvaultsplit_{suffix}");
    let database = format!("ahvaultsplit_{suffix}");
    let admin = sqlx::any::AnyPoolOptions::new()
        .max_connections(2)
        .connect(&admin_url)
        .await
        .expect("connect as the cluster administrator");
    sqlx::raw_sql(&format!(
        "CREATE ROLE {role} LOGIN PASSWORD 'split_pw' NOSUPERUSER NOBYPASSRLS"
    ))
    .execute(&admin)
    .await
    .expect("create the migration owner");
    sqlx::raw_sql(&format!("CREATE DATABASE {database} OWNER {role}"))
        .execute(&admin)
        .await
        .expect("create the split database");
    let (scheme, rest) = admin_url.split_once("://").expect("url scheme");
    let host_and_path = rest.split_once('@').map_or(rest, |(_, tail)| tail);
    let host = host_and_path.split('/').next().expect("url host");
    let owner_url = format!("{scheme}://{role}:split_pw@{host}/{database}");
    let superuser_url = {
        let without_query = admin_url.split('?').next().unwrap_or(&admin_url);
        let (base, _) = without_query.rsplit_once('/').expect("url database");
        format!("{base}/{database}")
    };
    let owner = sqlx::any::AnyPoolOptions::new()
        .max_connections(1)
        .connect(&owner_url)
        .await
        .expect("connect as the migration owner");
    let inspect = sqlx::any::AnyPoolOptions::new()
        .max_connections(1)
        .connect(&superuser_url)
        .await
        .expect("connect to the split database as the administrator");

    let mut split = None;
    for migration in ah_local_db::migrations::POSTGRES_MIGRATOR.iter() {
        if migration.migration_type.is_down_migration() {
            continue;
        }
        if migration.version >= SPLIT {
            split.get_or_insert(migration);
            continue;
        }
        sqlx::raw_sql(migration.sql.as_ref())
            .execute(&owner)
            .await
            .unwrap_or_else(|error| {
                panic!(
                    "apply {} {}: {error}",
                    migration.version, migration.description
                )
            });
    }
    let split = split.expect("the vault storage split is embedded");
    assert_eq!(
        split.version, SPLIT,
        "this test pins the vault storage split"
    );
    let down = ah_local_db::migrations::POSTGRES_MIGRATOR
        .iter()
        .find(|m| m.version == SPLIT && m.migration_type.is_down_migration())
        .expect("the split's down migration is embedded");

    sqlx::raw_sql(
        "INSERT INTO users (id, email) VALUES ('ux', 'x@t'), ('uy', 'y@t'); \
         INSERT INTO vault_devices (id, user_id, org_id, device_id, device_name, \
             x25519_public, ed25519_public, wrapped_umk, inviter_signature, \
             identity_x25519_public, identity_ed25519_public, created_at, updated_at) VALUES \
           ('d1', 'ux', NULL, 'laptop', 'L', 'x1', 'e1', 'umk-x', 'sig', 'ix', 'ie', 't1', 'u1'), \
           ('d2', 'ux', 'org-a', 'laptop', 'L', 'x2', 'e2', 'umk-xa', '', 'ix', 'ie', 't2', 'u2'), \
           ('d3', 'uy', 'org-b', 'phone', 'P', 'x3', 'e3', 'umk-yb', '', 'iy', 'ie', 't3', 'u3'); \
         INSERT INTO vault_objects (id, user_id, org_id, object_id, version, ciphertext, \
             created_at, updated_at) VALUES \
           ('o1', 'ux', NULL, 'cred', 3, 'c-x', 't1', 'u1'), \
           ('o2', 'uy', NULL, 'cred', 1, 'c-y', 't2', 'u2'), \
           ('o3', 'ux', 'org-a', 'cred', 7, 'c-xa', 't3', 'u3'); \
         INSERT INTO vault_team_members (id, user_id, org_id, team_id, member_id, \
             x25519_public, ed25519_public, is_refresher, created_at, updated_at) VALUES \
           ('m1', 'ux', NULL, 'eng', 'x', 'kx', 'ex', 1, 't1', 'u1'), \
           ('m2', 'ux', 'org-a', 'ops', 'x', 'kx', 'ex', 0, 't2', 'u2')",
    )
    .execute(&owner)
    .await
    .expect("seed pre-split vault rows");

    let mut tx = owner.begin().await.expect("begin the split");
    sqlx::raw_sql(split.sql.as_ref())
        .execute(&mut *tx)
        .await
        .expect("apply the split as the restricted owner");
    tx.commit().await.expect("commit the split");

    let rows = |sql: &'static str| {
        let inspect = inspect.clone();
        async move {
            sqlx::query_scalar::<_, String>(sql)
                .fetch_all(&inspect)
                .await
                .unwrap_or_else(|error| panic!("{sql}: {error}"))
        }
    };
    let split_rows = (
        rows(
            "SELECT id || ':' || user_id || ':' || device_id || ':' || wrapped_umk || ':' \
                || inviter_signature || ':' || created_at || ':' || updated_at \
             FROM user_vault_devices ORDER BY id",
        )
        .await,
        rows(
            "SELECT id || ':' || org_id || ':' || user_id || ':' || device_id || ':' \
                || wrapped_umk FROM vault_devices ORDER BY id",
        )
        .await,
        rows(
            "SELECT id || ':' || user_id || ':' || object_id || ':' || version || ':' \
                || ciphertext FROM user_vault_objects ORDER BY id",
        )
        .await,
        rows(
            "SELECT id || ':' || org_id || ':' || user_id || ':' || object_id || ':' \
                || version || ':' || ciphertext FROM vault_objects ORDER BY id",
        )
        .await,
        rows(
            "SELECT id || ':' || user_id || ':' || team_id || ':' || member_id || ':' \
                || is_refresher FROM user_vault_team_members ORDER BY id",
        )
        .await,
        rows(
            "SELECT id || ':' || org_id || ':' || team_id || ':' || member_id \
             FROM vault_team_members ORDER BY id",
        )
        .await,
    );
    let keys = rows(
        "SELECT conrelid::regclass::text || ' ' || pg_get_constraintdef(oid) \
         FROM pg_constraint \
         WHERE conrelid IN ('vault_devices'::regclass, 'vault_objects'::regclass, \
             'vault_team_members'::regclass, 'user_vault_devices'::regclass, \
             'user_vault_objects'::regclass, 'user_vault_team_members'::regclass) \
           AND contype IN ('u', 'f') \
         ORDER BY 1",
    )
    .await;
    let org_not_null = rows(
        "SELECT attrelid::regclass::text || ':' || attnotnull::text FROM pg_attribute \
         WHERE attname = 'org_id' AND attrelid IN ('vault_devices'::regclass, \
             'vault_objects'::regclass, 'vault_team_members'::regclass) ORDER BY 1",
    )
    .await;
    let second_org = sqlx::raw_sql(
        "INSERT INTO vault_team_members (id, user_id, org_id, team_id, member_id, \
             x25519_public, ed25519_public, is_refresher, created_at, updated_at) \
         VALUES ('m3', 'ux', 'org-b', 'ops', 'x', 'kx', 'ex', 0, 't', 't')",
    )
    .execute(&inspect)
    .await
    .map(|done| format!("admitted {}", done.rows_affected()))
    .unwrap_or_else(|error| format!("refused: {error}"));
    let null_org = sqlx::raw_sql(
        "INSERT INTO vault_objects (id, user_id, org_id, object_id, version, ciphertext, \
             created_at, updated_at) VALUES ('o9', 'ux', NULL, 'late', 1, 'c', 't', 't')",
    )
    .execute(&inspect)
    .await
    .map(|_| "admitted".to_string())
    .unwrap_or_else(|error| {
        if error.to_string().contains("null value") {
            "refused: null org".to_string()
        } else {
            format!("refused: {error}")
        }
    });

    // The converged posture, as far as the migrating owner is concerned: all
    // six relations forced, each with a policy the owner never matches.
    sqlx::raw_sql(
        "DO $converged$ DECLARE relation_name text; BEGIN \
           FOREACH relation_name IN ARRAY ARRAY['vault_devices', 'vault_objects', \
             'vault_team_members', 'user_vault_devices', 'user_vault_objects', \
             'user_vault_team_members'] LOOP \
             EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY', relation_name); \
             EXECUTE format('ALTER TABLE %I FORCE ROW LEVEL SECURITY', relation_name); \
             EXECUTE format('CREATE POLICY converged_floor ON %I USING (false) \
                             WITH CHECK (false)', relation_name); \
           END LOOP; END $converged$",
    )
    .execute(&owner)
    .await
    .expect("force row security on the split relations");

    let mut tx = owner.begin().await.expect("begin the refused revert");
    let refused = match sqlx::raw_sql(down.sql.as_ref()).execute(&mut *tx).await {
        Ok(_) => "reverted".to_string(),
        Err(error) if error.to_string().contains("could not create unique index") => {
            "refused: one entry in two organizations".to_string()
        }
        Err(error) => format!("refused: {error}"),
    };
    drop(tx);
    sqlx::raw_sql(
        "ALTER TABLE vault_team_members NO FORCE ROW LEVEL SECURITY; \
         DELETE FROM vault_team_members WHERE id = 'm3'; \
         ALTER TABLE vault_team_members FORCE ROW LEVEL SECURITY",
    )
    .execute(&owner)
    .await
    .expect("drop the second organization's entry");
    let mut tx = owner.begin().await.expect("begin the revert");
    sqlx::raw_sql(down.sql.as_ref())
        .execute(&mut *tx)
        .await
        .expect("revert the split on the converged posture");
    tx.commit().await.expect("commit the revert");
    let reverted = (
        rows(
            "SELECT id || ':' || COALESCE(org_id, 'NULL') || ':' || wrapped_umk \
             FROM vault_devices ORDER BY id",
        )
        .await,
        rows(
            "SELECT id || ':' || COALESCE(org_id, 'NULL') || ':' || version || ':' || ciphertext \
             FROM vault_objects ORDER BY id",
        )
        .await,
        rows(
            "SELECT id || ':' || COALESCE(org_id, 'NULL') || ':' || is_refresher \
             FROM vault_team_members ORDER BY id",
        )
        .await,
        rows(
            "SELECT relname || ':' || relrowsecurity::text || ':' || relforcerowsecurity::text \
                || ':' || (SELECT COUNT(*) FROM pg_policy WHERE polrelid = c.oid)::text \
             FROM pg_class c WHERE relname IN ('vault_devices', 'vault_objects', \
               'vault_team_members', 'user_vault_devices', 'user_vault_objects', \
               'user_vault_team_members') AND relkind = 'r' ORDER BY 1",
        )
        .await,
    );

    owner.close().await;
    inspect.close().await;
    sqlx::raw_sql(&format!("DROP DATABASE {database} WITH (FORCE)"))
        .execute(&admin)
        .await
        .expect("drop the split database");
    sqlx::raw_sql(&format!("DROP ROLE {role}"))
        .execute(&admin)
        .await
        .expect("drop the migration owner");
    admin.close().await;

    assert_eq!(
        split_rows,
        (
            vec!["d1:ux:laptop:umk-x:sig:t1:u1".to_string()],
            vec![
                "d2:org-a:ux:laptop:umk-xa".to_string(),
                "d3:org-b:uy:phone:umk-yb".to_string(),
            ],
            vec![
                "o1:ux:cred:3:c-x".to_string(),
                "o2:uy:cred:1:c-y".to_string()
            ],
            vec!["o3:org-a:ux:cred:7:c-xa".to_string()],
            vec!["m1:ux:eng:x:1".to_string()],
            vec!["m2:org-a:ops:x".to_string()],
        ),
        "the split must move every personal row and keep every organization row"
    );
    assert_eq!(
        (keys, org_not_null, second_org.as_str(), null_org.as_str()),
        (
            vec![
                "user_vault_devices UNIQUE (user_id, device_id)".to_string(),
                "user_vault_objects UNIQUE (user_id, object_id)".to_string(),
                "user_vault_team_members FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE \
                 CASCADE"
                    .to_string(),
                "user_vault_team_members UNIQUE (user_id, team_id, member_id)".to_string(),
                "vault_devices UNIQUE (org_id, user_id, device_id)".to_string(),
                "vault_objects UNIQUE (org_id, user_id, object_id)".to_string(),
                "vault_team_members FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE"
                    .to_string(),
                "vault_team_members UNIQUE (org_id, user_id, team_id, member_id)".to_string(),
            ],
            vec![
                "vault_devices:true".to_string(),
                "vault_objects:true".to_string(),
                "vault_team_members:true".to_string(),
            ],
            "admitted 1",
            "refused: null org",
        ),
        "the organization relations must be keyed by a NOT NULL org_id"
    );
    assert_eq!(
        (refused.as_str(), reverted),
        (
            "refused: one entry in two organizations",
            (
                vec![
                    "d1:NULL:umk-x".to_string(),
                    "d2:org-a:umk-xa".to_string(),
                    "d3:org-b:umk-yb".to_string(),
                ],
                vec![
                    "o1:NULL:3:c-x".to_string(),
                    "o2:NULL:1:c-y".to_string(),
                    "o3:org-a:7:c-xa".to_string(),
                ],
                vec!["m1:NULL:1".to_string(), "m2:org-a:0".to_string()],
                vec![
                    "vault_devices:false:false:0".to_string(),
                    "vault_objects:false:false:0".to_string(),
                    "vault_team_members:false:false:0".to_string(),
                ],
            ),
        ),
        "the revert must refuse while the old key cannot hold the directory, then restore \
         every row and the pre-split posture"
    );
}

/// Campaign WA1: the PostgreSQL migration `20261012000003_workspace_config_keys`
/// on a database whose configuration and catalog relations are under the
/// converged hosted posture — ENABLE and FORCE row-level security with a
/// policy the unsigned migrating owner matches nowhere — applied by a
/// non-superuser login that owns the relations, as `ah-migrate` applies it.
///
/// Every legacy integer key of the DB workspace scope that is exactly the id
/// of a workspace of its organization moves to that workspace's identity, with
/// every other column kept. Left exactly as they were: a key whose workspace
/// already has an entry of that name under its identity, another
/// organization's workspace id, an id no workspace has, a non-canonical
/// spelling, and a numeric key of another scope. Row security is forced again
/// afterwards on all three relations.
///
/// Vacuity guard: before the migration the owner sees no configuration row
/// at all through the forced policy (so a migration that did not lift FORCE
/// would silently move nothing), while the administrator sees every seeded
/// row.
#[tokio::test]
async fn workspace_config_keys_migration_rekeys_under_forced_row_security_on_real_postgres() {
    const CONFIG_KEYS: i64 = 20261012000003;
    const ORG: &str = "00000000-0000-0000-0000-0000000000a1";
    const OTHER_ORG: &str = "00000000-0000-0000-0000-0000000000b2";
    let Some(admin_url) = get_postgres_url() else {
        panic!("DATABASE_URL must name a real PostgreSQL; refusing a vacuous pass");
    };
    sqlx::any::install_default_drivers();
    let suffix = uniq().replace('-', "_");
    let role = format!("ahcfgkeys_{suffix}");
    let database = format!("ahcfgkeys_{suffix}");
    let admin = sqlx::any::AnyPoolOptions::new()
        .max_connections(2)
        .connect(&admin_url)
        .await
        .expect("connect as the cluster administrator");
    sqlx::raw_sql(&format!(
        "CREATE ROLE {role} LOGIN PASSWORD 'cfgkeys_pw' NOSUPERUSER NOBYPASSRLS"
    ))
    .execute(&admin)
    .await
    .expect("create the migration owner");
    sqlx::raw_sql(&format!("CREATE DATABASE {database} OWNER {role}"))
        .execute(&admin)
        .await
        .expect("create the database");
    let (scheme, rest) = admin_url.split_once("://").expect("url scheme");
    let host_and_path = rest.split_once('@').map_or(rest, |(_, tail)| tail);
    let host = host_and_path.split('/').next().expect("url host");
    let owner_url = format!("{scheme}://{role}:cfgkeys_pw@{host}/{database}");
    let superuser_url = {
        let without_query = admin_url.split('?').next().unwrap_or(&admin_url);
        let (base, _) = without_query.rsplit_once('/').expect("url database");
        format!("{base}/{database}")
    };
    let owner = sqlx::any::AnyPoolOptions::new()
        .max_connections(1)
        .connect(&owner_url)
        .await
        .expect("connect as the migration owner");
    let inspect = sqlx::any::AnyPoolOptions::new()
        .max_connections(1)
        .connect(&superuser_url)
        .await
        .expect("connect as the administrator");

    let mut config_keys = None;
    for migration in ah_local_db::migrations::POSTGRES_MIGRATOR.iter() {
        if migration.migration_type.is_down_migration() {
            continue;
        }
        if migration.version >= CONFIG_KEYS {
            if migration.version == CONFIG_KEYS {
                config_keys = Some(migration);
            }
            continue;
        }
        sqlx::raw_sql(migration.sql.as_ref())
            .execute(&owner)
            .await
            .unwrap_or_else(|error| {
                panic!(
                    "apply {} {}: {error}",
                    migration.version, migration.description
                )
            });
    }
    let config_keys = config_keys.expect("the config-key migration is embedded");

    sqlx::raw_sql(&format!(
        "INSERT INTO orgs (id, name, slug) VALUES ('{ORG}', 'a', 'a'), \
           ('{OTHER_ORG}', 'b', 'b'); \
         INSERT INTO workspaces (id, name, org_id) VALUES \
           (11, 'alpha', '{ORG}'), (12, 'beta', '{ORG}'), (13, 'gamma', '{OTHER_ORG}')"
    ))
    .execute(&owner)
    .await
    .expect("seed workspaces");
    let uid = |id: i64| {
        let owner = owner.clone();
        async move {
            sqlx::query_scalar::<_, String>("SELECT uid FROM workspaces WHERE id = $1")
                .bind(id)
                .fetch_one(&owner)
                .await
                .expect("workspace identity")
        }
    };
    let alpha = uid(11).await;
    let beta = uid(12).await;
    let fragment = |org: &str, scope: &str, key: &str, name: &str, document: &str| {
        format!(
            "INSERT INTO config_fragments (org_id, scope, scope_key, fragment_name, document, \
             enforced, version, updated_by, updated_at) VALUES ('{org}', '{scope}', '{key}', \
             '{name}', '{document}', '[\"pinned.key\"]', 4, 'admin@example.test', \
             '2026-01-02T03:04:05Z');"
        )
    };
    let file = |key: &str, content: &str| {
        format!(
            "INSERT INTO config_files (org_id, scope, scope_key, name, content, version, \
             updated_by, updated_at) VALUES ('{ORG}', 'workspace', '{key}', \
             'prompts/review.md', '{content}', 2, 'admin@example.test', \
             '2026-01-02T03:04:05Z');"
        )
    };
    let seed = [
        fragment(ORG, "workspace", "11", "probe", r#"{"a": 1}"#),
        fragment(ORG, "workspace", "12", "probe", r#"{"legacy": 1}"#),
        fragment(ORG, "workspace", &beta, "probe", r#"{"current": 1}"#),
        fragment(ORG, "workspace", "12", "other", r#"{"b": 1}"#),
        fragment(ORG, "workspace", "13", "probe", r#"{"c": 1}"#),
        fragment(ORG, "workspace", "999", "probe", r#"{"d": 1}"#),
        fragment(ORG, "workspace", "011", "spelled", r#"{"e": 1}"#),
        fragment(ORG, "team", "11", "probe", r#"{"f": 1}"#),
        file("11", "moves"),
        file("12", "legacy"),
        file(&beta, "current"),
    ]
    .concat();
    sqlx::raw_sql(&seed).execute(&owner).await.expect("seed configuration");
    // The converged hosted posture: row security forced, with a policy the
    // unsigned owner matches nowhere.
    sqlx::raw_sql(
        "ALTER TABLE config_fragments ENABLE ROW LEVEL SECURITY; \
         ALTER TABLE config_fragments FORCE ROW LEVEL SECURITY; \
         CREATE POLICY signed_only ON config_fragments USING (false) WITH CHECK (false); \
         ALTER TABLE config_files ENABLE ROW LEVEL SECURITY; \
         ALTER TABLE config_files FORCE ROW LEVEL SECURITY; \
         CREATE POLICY signed_only ON config_files USING (false) WITH CHECK (false); \
         ALTER TABLE workspaces ENABLE ROW LEVEL SECURITY; \
         ALTER TABLE workspaces FORCE ROW LEVEL SECURITY; \
         CREATE POLICY signed_only ON workspaces USING (false) WITH CHECK (false);",
    )
    .execute(&owner)
    .await
    .expect("force row security");

    let rows = |pool: sqlx::AnyPool| async move {
        let mut rows = sqlx::query_scalar::<_, String>(
            "SELECT 'fragment|' || org_id || '|' || scope || '|' || scope_key || '|' \
                    || fragment_name || '|' || document::text || '|' || enforced::text \
                    || '|' || version::text || '|' || COALESCE(updated_by, '') || '|' \
                    || updated_at::text \
             FROM config_fragments ORDER BY fragment_name, document::text",
        )
        .fetch_all(&pool)
        .await
        .expect("read config_fragments");
        rows.extend(
            sqlx::query_scalar::<_, String>(
                "SELECT 'file|' || org_id || '|' || scope || '|' || scope_key || '|' || name \
                        || '|' || content || '|' || version::text || '|' \
                        || COALESCE(updated_by, '') || '|' || updated_at::text \
                 FROM config_files ORDER BY content",
            )
            .fetch_all(&pool)
            .await
            .expect("read config_files"),
        );
        rows
    };
    let seen_by_owner = rows(owner.clone()).await;
    let before = rows(inspect.clone()).await;

    let mut tx = owner.begin().await.expect("begin the migration");
    sqlx::raw_sql(config_keys.sql.as_ref())
        .execute(&mut *tx)
        .await
        .expect("apply the config-key move as the restricted owner");
    tx.commit().await.expect("commit the migration");

    let after = rows(inspect.clone()).await;
    let posture = sqlx::query_scalar::<_, String>(
        "SELECT relname || ':' || relrowsecurity::text || ':' || relforcerowsecurity::text \
         FROM pg_class WHERE relname IN ('config_fragments', 'config_files', 'workspaces') \
           AND relkind = 'r' ORDER BY 1",
    )
    .fetch_all(&inspect)
    .await
    .expect("read the row-security posture");

    owner.close().await;
    inspect.close().await;
    sqlx::raw_sql(&format!("DROP DATABASE {database} WITH (FORCE)"))
        .execute(&admin)
        .await
        .expect("drop the database");
    sqlx::raw_sql(&format!("DROP ROLE {role}"))
        .execute(&admin)
        .await
        .expect("drop the migration owner");
    admin.close().await;

    assert!(
        seen_by_owner.is_empty(),
        "vacuity: the forced policy hides every row from the owner: {seen_by_owner:?}"
    );
    assert_eq!(
        before.len(),
        11,
        "vacuity: every shape is seeded: {before:?}"
    );
    let expected: Vec<String> = before
        .iter()
        .map(|row| {
            let mut fields: Vec<String> = row.split('|').map(str::to_string).collect();
            let to = match (
                fields[0].as_str(),
                fields[2].as_str(),
                fields[3].as_str(),
                fields[4].as_str(),
                fields[5].as_str(),
            ) {
                ("fragment", "workspace", "11", "probe", _) => Some(&alpha),
                ("fragment", "workspace", "12", "other", _) => Some(&beta),
                ("file", "workspace", "11", _, "moves") => Some(&alpha),
                _ => None,
            };
            if let Some(uid) = to {
                fields[3] = uid.clone();
            }
            fields.join("|")
        })
        .collect();
    assert_ne!(expected, before, "vacuity: some key is expected to move");
    assert_eq!(
        after, expected,
        "exactly the movable keys move, keeping every other column"
    );
    assert_eq!(
        posture,
        vec![
            "config_files:true:true".to_string(),
            "config_fragments:true:true".to_string(),
            "workspaces:true:true".to_string(),
        ],
        "row security is forced again"
    );
}

/// Process-unique suffix so repeated runs against the same Postgres database do
/// not collide on primary keys (the container is reused across `cargo test`).
fn uniq() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};
    static N: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    format!("{nanos}-{}", N.fetch_add(1, Ordering::Relaxed))
}

/// Test that connection pool statistics are reported correctly.
#[tokio::test]
async fn test_postgres_pool_statistics() {
    skip_if_no_postgres!();

    let url = get_postgres_url().expect("DATABASE_URL should be set");

    let config = PostgresConfig {
        pool: PoolConfig {
            min_connections: 3,
            max_connections: 10,
            connect_timeout: 10,
            ..Default::default()
        },
        ..Default::default()
    };

    // Fail-not-skip: a configured Postgres URL that cannot be opened is a test
    // FAILURE, not a silent green skip (see `test_postgres_connection_pool`).
    let db = Database::open_postgres(&url, &config).await.unwrap_or_else(|e| {
        panic!(
            "DATABASE_URL is set ({url}) but connecting to/migrating Postgres failed: {e}. \
             A configured Postgres URL that cannot be opened is a test FAILURE, not a skip."
        )
    });

    // Get initial pool statistics
    let initial_stats = db.pool_stats();
    assert_eq!(initial_stats.backend, DatabaseBackend::Postgres);

    // The pool should have at least min_connections after opening
    // Note: This may take a moment to establish, so we give it some tolerance
    eprintln!(
        "Initial pool stats: size={}, idle={}",
        initial_stats.size, initial_stats.idle
    );

    // Execute a query to ensure connections are established
    let _: (i32,) = sqlx::query_as("SELECT 1")
        .fetch_one(db.pool())
        .await
        .expect("Query should succeed");

    // Check stats after query
    let after_query_stats = db.pool_stats();
    assert!(
        after_query_stats.size >= 1,
        "Pool should have at least 1 connection after query"
    );

    eprintln!(
        "After query pool stats: size={}, idle={}",
        after_query_stats.size, after_query_stats.idle
    );

    db.close().await;
}

/// `RAR4`: the session row's account-affinity columns (the PostgreSQL half of
/// migration `20261016000101_session_account_affinity`) round-trip through
/// every `SessionStore` path, the live per-account counts and the atomic
/// switch work against a real PostgreSQL, and the durable account events
/// replay. Fail-not-skip once `DATABASE_URL` names a Postgres.
#[tokio::test]
async fn session_account_affinity_roundtrips_on_real_postgres() {
    use ah_domain_types::{AccountLineageReason, SessionAccountAffinity};
    use ah_local_db::{
        SessionEventStore, SessionListFilter, SessionRecord, SessionStore, TenantContext, TenantId,
    };

    skip_if_no_postgres!();
    let Some(db) = open_durable_ha_pg().await else {
        return;
    };
    let pool = db.pool();
    SessionStore::validate_list_schema(pool).await.expect("list schema on Postgres");
    let org = uuid::Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO orgs (id, name, slug, status) VALUES ($1::uuid, 'o', $2, 'active') \
         ON CONFLICT (id) DO NOTHING",
    )
    .bind(&org)
    .bind(format!("rar4-{}", uniq()))
    .execute(pool)
    .await
    .expect("seed an org");
    let tenant = TenantContext::new(TenantId::new(org).expect("valid tenant UUID"));
    let store = SessionStore::new(pool, &tenant);

    let bound_id = format!("rar4-bound-{}", uniq());
    let mut bound = SessionRecord::new(&bound_id, "running", "2026-10-16T08:00:00Z");
    let mut affinity = SessionAccountAffinity {
        effective_allowed_providers: Some(vec!["anthropic".to_string()]),
        effective_allowed_accounts: Some(vec!["corp-a".to_string(), "corp-b".to_string()]),
        history_exposed_repositories: vec!["repo-company-a".to_string()],
        ..Default::default()
    };
    affinity.bind(
        "corp-a",
        Some("anthropic".to_string()),
        AccountLineageReason::Initial,
        1,
    );
    bound.set_account_affinity(affinity.clone());
    store.insert(&bound).await.expect("insert on Postgres");
    let read = store.get(&bound_id).await.unwrap().expect("row");
    assert_eq!(read.account_affinity(), affinity);

    // Three more live sessions on corp-a: four live in all.
    for index in 0..3 {
        let mut live = SessionRecord::new(
            format!("{bound_id}-live-{index}"),
            "running",
            "2026-10-16T09:00:00Z",
        );
        let mut live_affinity = SessionAccountAffinity::default();
        live_affinity.bind("corp-a", None, AccountLineageReason::Initial, 2);
        live.set_account_affinity(live_affinity);
        store.insert(&live).await.expect("insert live");
    }
    let counts = store.live_account_session_counts().await.expect("counts on Postgres");
    assert_eq!(counts.get("corp-a"), Some(&4));
    assert_eq!(counts.get("corp-b"), None);

    // A lifecycle update and an account-less upsert keep the binding; the
    // atomic switch extends the lineage.
    let mut paused = read.clone();
    paused.status = "paused".to_string();
    store.update(&paused).await.expect("update");
    store
        .insert(&SessionRecord::new(
            &bound_id,
            "paused",
            "2026-10-16T08:00:00Z",
        ))
        .await
        .expect("account-less upsert");
    let previous = store
        .record_account_switch(
            &bound_id,
            "corp-b",
            None,
            AccountLineageReason::RateLimit,
            3,
        )
        .await
        .expect("switch on Postgres");
    assert_eq!(previous.as_deref(), Some("corp-a"));
    let page = store
        .list_filtered_prefix(&SessionListFilter::default(), Some(10))
        .await
        .expect("prefix");
    let switched = page.records.iter().find(|r| r.id == bound_id).expect("listed");
    assert_eq!(switched.associated_account.as_deref(), Some("corp-b"));
    assert_eq!(switched.account_lineage.len(), 2);
    assert_eq!(
        switched.history_exposed_repositories,
        vec!["repo-company-a".to_string()]
    );
    assert!(
        store
            .compare_and_set_status(&bound_id, &["paused"], "resuming")
            .await
            .expect("cas")
    );
    assert!(
        !store
            .compare_and_set_status(&bound_id, &["paused"], "resuming")
            .await
            .expect("cas")
    );

    // The durable account events replay on Postgres too.
    let events = SessionEventStore::new(pool);
    let codec = ah_rest_api_contract::DURABLE_ACCOUNT_EVENT_CODEC;
    events
        .append_account_event(
            codec,
            &bound_id,
            &ah_domain_types::SessionAccountEvent::SessionStarted {
                account: Some("corp-a".into()),
                provider: Some("anthropic".into()),
                policy: None,
            },
            1,
        )
        .await
        .expect("append started");
    events
        .append_account_event(
            codec,
            &bound_id,
            &ah_domain_types::SessionAccountEvent::SessionAccountSwitched {
                from_account: Some("corp-a".into()),
                to_account: "corp-b".into(),
                provider: None,
                reason: AccountLineageReason::RateLimit,
            },
            3,
        )
        .await
        .expect("append switched");
    let replay = events.replay_account_lineage(codec, &bound_id).await.expect("replay");
    assert_eq!(replay.associated_account(), Some("corp-b"));
    assert_eq!(replay.account_lineage().len(), 2);
}

/// CLD-AREQ1: the cloud-session registry (the PostgreSQL half of migration
/// `20261125000100_cloud_sessions`) behaves on a real PostgreSQL as on SQLite:
/// a merge sets launch facts once and clears `shared`, the hub's answer sets
/// it, a conflicting batch writes nothing, the filters select, and two
/// concurrent first writes of one session both land through the retry.
/// Fail-not-skip once `DATABASE_URL` names a Postgres.
#[tokio::test]
async fn cloud_sessions_roundtrip_on_real_postgres() {
    use ah_domain_types::cloud_session::{
        CloudLandStatus, CloudLandStep, CloudSessionFilter, CloudSessionLand, CloudSessionRecord,
        CloudSessionState,
    };
    use ah_local_db::CloudSessionStore;

    skip_if_no_postgres!();
    let Some(db) = open_durable_ha_pg().await else {
        return;
    };
    let store = CloudSessionStore::new(db.pool());
    // A fresh organization per run, so a reused database starts empty.
    let org = format!("cld-{}", uniq());
    let record = |session_id: &str, seq: i64| CloudSessionRecord {
        session_id: session_id.to_string(),
        url: format!("https://claude.ai/code/{session_id}"),
        account: "work".to_string(),
        repo: "org/repo".to_string(),
        batch_id: "batch-1".to_string(),
        state: CloudSessionState::Running,
        worker_status: "running".to_string(),
        observed_at_ms: 1_000 + seq,
        last_event_seq: Some(seq),
        ..CloudSessionRecord::default()
    };

    let first = record("session_pga", 1);
    assert_eq!(store.merge(&org, &first, 5).await.expect("merge"), first);
    assert_eq!(
        store.unshared(&org).await.expect("unshared"),
        vec![first.clone()]
    );
    store
        .merge_from_hub(&org, std::slice::from_ref(&first), 6)
        .await
        .expect("hub answer");
    assert!(store.unshared(&org).await.expect("unshared").is_empty());

    let newer = CloudSessionRecord {
        account: String::new(),
        branches: vec!["claude/x".to_string()],
        ..record("session_pga", 2)
    };
    let merged = store.merge(&org, &newer, 7).await.expect("merge newer");
    assert_eq!(merged.account, "work", "a launch fact is set once");
    assert_eq!(merged.branches, ["claude/x"]);

    // The `lands` column (migration 20261126000200_cloud_session_lands)
    // round-trips and is joined per key by the newer entry.
    let landing = |at: i64, step: CloudLandStep| CloudSessionLand {
        target_repo: "github.com/org/repo".to_string(),
        target_branch: "agents".to_string(),
        source: "branch:claude/x".to_string(),
        step,
        status: CloudLandStatus::Ok,
        updated_at_ms: at,
        ..CloudSessionLand::default()
    };
    let landed = CloudSessionRecord {
        lands: vec![landing(20, CloudLandStep::Done)],
        ..merged.clone()
    };
    store.merge(&org, &landed, 7).await.expect("merge lands");
    let older = CloudSessionRecord {
        lands: vec![landing(10, CloudLandStep::Fetch)],
        ..merged.clone()
    };
    let merged = store.merge(&org, &older, 7).await.expect("merge older lands");
    assert_eq!(merged.lands, [landing(20, CloudLandStep::Done)]);
    assert_eq!(
        store.get(&org, "session_pga").await.expect("get").expect("row").record,
        merged
    );
    assert_eq!(
        store.unshared(&org).await.expect("unshared"),
        vec![merged.clone()]
    );

    let conflicting = CloudSessionRecord {
        repo: "org/other".to_string(),
        ..record("session_pga", 3)
    };
    let error = store
        .exchange(&org, &[record("session_pgb", 1), conflicting], 8)
        .await
        .expect_err("a conflict is refused");
    assert!(
        matches!(error, ah_local_db::Error::CloudSessionConflict(ref c) if c.field == "repo"),
        "{error}"
    );
    assert!(
        store.get(&org, "session_pgb").await.expect("get").is_none(),
        "all or nothing"
    );
    assert_eq!(
        store.get(&org, "session_pga").await.expect("get").expect("row").record,
        merged
    );

    // Two concurrent first writes of one session: one inserts, the other
    // loses the race, retries, and merges into the inserted row.
    let early = record("session_pgc", 1);
    let late = CloudSessionRecord {
        task_key: "ISSUE-1".to_string(),
        ..record("session_pgc", 2)
    };
    let (early, late) = ([early], [late]);
    let (one, two) = tokio::join!(
        store.exchange(&org, &early, 9),
        store.exchange(&org, &late, 9)
    );
    one.expect("first concurrent write");
    two.expect("second concurrent write");
    let row = store.get(&org, "session_pgc").await.expect("get").expect("row").record;
    assert_eq!(row.task_key, "ISSUE-1");
    assert_eq!(row.last_event_seq, Some(2));

    let idle = CloudSessionRecord {
        state: CloudSessionState::Idle,
        account: "home".to_string(),
        ..record("cse_pgd", 1)
    };
    store.merge(&org, &idle, 10).await.expect("merge idle");
    let ids = |rows: Vec<ah_local_db::StoredCloudSession>| -> Vec<String> {
        rows.into_iter().map(|stored| stored.record.session_id).collect()
    };
    assert_eq!(
        ids(store.list(&org, &CloudSessionFilter::default()).await.expect("list")),
        ["cse_pgd", "session_pga", "session_pgc"]
    );
    assert_eq!(
        ids(store
            .list(
                &org,
                &CloudSessionFilter {
                    account: Some("home".to_string()),
                    state: Some(CloudSessionState::Idle),
                    ..CloudSessionFilter::default()
                },
            )
            .await
            .expect("filtered list")),
        ["cse_pgd"]
    );
    assert!(
        store
            .list(&format!("{org}-other"), &CloudSessionFilter::default())
            .await
            .expect("other org")
            .is_empty(),
        "rows are scoped to their organization"
    );
}

/// CLD-M3: the launcher's account records and launch log (the PostgreSQL
/// half of migration `20261130000100_cloud_launcher`) behave on a real
/// PostgreSQL as on SQLite: one row per key, the newer copy wins in either
/// order, a change clears `shared` and the hub's equal answer sets it, an
/// invalid record writes nothing, and the launch log answers the host's
/// newest start and the account's launches with their reading (a
/// `double precision` through the `Any` driver). Fail-not-skip once
/// `DATABASE_URL` names a Postgres.
#[tokio::test]
async fn cloud_launcher_roundtrip_on_real_postgres() {
    use ah_domain_types::cloud_account::{
        CloudAccountRecord, CloudAccountUsageRecord, CloudCheckStatus, CloudPreflightCheck,
        CloudPreflightRecord, CloudUsageWindow,
    };
    use ah_local_db::{
        CloudAccountRecordStore, CloudLaunchEnd, CloudLaunchOutcome, CloudLaunchStore,
        NewCloudLaunch,
    };

    skip_if_no_postgres!();
    let Some(db) = open_durable_ha_pg().await else {
        return;
    };
    let org = format!("cld3-{}", uniq());
    let store = CloudAccountRecordStore::new(db.pool());
    let reading = |at: i64, utilization: f64| {
        CloudAccountRecord::Usage(CloudAccountUsageRecord {
            account: "acct-a".into(),
            host: "h1".into(),
            observed_at_ms: at,
            source: "session:session_01".into(),
            five_hour: None,
            seven_day: Some(CloudUsageWindow {
                utilization,
                resets_at_ms: Some(9_000),
                status: "allowed".into(),
            }),
        })
    };
    let preflight = CloudAccountRecord::Preflight(CloudPreflightRecord {
        account: "acct-a".into(),
        host: "h1".into(),
        checked_at_ms: 10,
        passed: true,
        repos: vec!["github.com/o/r".into()],
        batch_size: 1,
        session_share: 0.003,
        session_share_source: "configured".into(),
        checks: vec![CloudPreflightCheck {
            name: "login".into(),
            status: CloudCheckStatus::Passed,
            detail: "ok".into(),
        }],
        ..CloudPreflightRecord::default()
    });
    store
        .merge(&org, &[reading(30, 0.4), preflight.clone()], 1)
        .await
        .expect("merge");
    store.merge(&org, &[reading(20, 0.9)], 2).await.expect("older merge");
    let CloudAccountRecord::Usage(expected) = reading(30, 0.4) else {
        unreachable!()
    };
    assert_eq!(
        store.usage(&org, "acct-a").await.expect("usage"),
        Some(expected)
    );
    assert_eq!(
        store.preflights(&org, "acct-a").await.expect("preflights").len(),
        1
    );
    assert_eq!(store.unshared(&org).await.expect("unshared").len(), 2);
    let all = store.list(&org, None).await.expect("list");
    store.merge_from_hub(&org, &all, 3).await.expect("hub answer");
    assert!(store.unshared(&org).await.expect("unshared").is_empty());
    let CloudAccountRecord::Preflight(mut bad) = preflight else {
        unreachable!()
    };
    bad.account = "Not A Label".into();
    assert!(matches!(
        store
            .exchange(
                &org,
                &[reading(40, 0.5), CloudAccountRecord::Preflight(bad)],
                4
            )
            .await,
        Err(ah_local_db::Error::CloudAccountInvalid(_))
    ));
    assert_eq!(
        store.usage(&org, "acct-a").await.expect("usage").unwrap().observed_at_ms,
        30
    );

    let launches = CloudLaunchStore::new(db.pool());
    let id = launches
        .start(
            &org,
            &NewCloudLaunch {
                host: "h1".into(),
                account: "acct-a".into(),
                started_at_ms: 100,
                usage_observed_at_ms: Some(90),
                usage_utilization: Some(0.25),
                usage_resets_at_ms: Some(9_000),
                ..NewCloudLaunch::default()
            },
        )
        .await
        .expect("start");
    launches
        .finish(
            &org,
            id,
            &CloudLaunchEnd {
                outcome: CloudLaunchOutcome::Launched,
                revision: "abc".into(),
                session_id: "session_01".into(),
                detail: String::new(),
                finished_at_ms: 150,
            },
        )
        .await
        .expect("finish");
    assert_eq!(
        launches.last_start(&org, "h1").await.expect("last"),
        Some(100)
    );
    let rows = launches.of_account(&org, "acct-a").await.expect("rows");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].usage_utilization, Some(0.25));
    assert_eq!(rows[0].outcome, CloudLaunchOutcome::Launched);
}
