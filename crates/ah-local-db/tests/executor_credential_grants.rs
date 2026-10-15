// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Executor credential grants (`specs/Durable-Execution-State-and-HA.md` §4,
//! "No long-lived secrets in durable payloads"; Batch S2): the single-use
//! reference a durable `ExecuteAgent` command carries instead of its
//! credentials.
//!
//! # Mocks
//!
//! None. Every scenario runs against the real migrated schema, on SQLite and
//! on PostgreSQL. PostgreSQL is mandatory (`DATABASE_URL`, provided by the
//! `just test-*` recipes' ephemeral cluster): its absence fails the test
//! rather than skipping half of it. The PostgreSQL half runs on the migrated
//! schema without the hosted floor `ah-migrate` converges (the hosted posture
//! is covered by `ah-rest-server`'s hosted tests). Each scenario uses fresh
//! command ids, so tests sharing the cluster's database never see each other's
//! rows.

#[path = "support/test_log.rs"]
mod test_log;

use ah_local_db::{
    CommandStore, CredentialGrantInstall, CredentialRedemptionError, Database, EnqueueCommand,
    ExecutorCredentialGrantStore, ExecutorCredentialKey, GrantBinding, NewCredentialGrant,
    OwnedExecutor, PoolConfig, PostgresConfig, SslMode, seal_credential_grant,
};
use test_log::TestLog;

const ORG: &str = "11111111-1111-4111-8111-111111111111";
const OTHER_ORG: &str = "22222222-2222-4222-8222-222222222222";
const OTHER_EXECUTOR: &str = "executor-other";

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
    Database::open_postgres(&url, &config)
        .await
        .expect("postgres opens and migrates")
}

fn key() -> ExecutorCredentialKey {
    ExecutorCredentialKey::from_bytes(&[0x42; 32]).expect("key")
}

fn command(executor: &str, command_id: &str, ttl: Option<i64>) -> EnqueueCommand {
    EnqueueCommand {
        command_id: command_id.to_string(),
        executor_id: executor.to_string(),
        cell_id: "cell".to_string(),
        shard_id: format!("shard-{command_id}"),
        org_id: ORG.to_string(),
        shard_epoch: 1,
        verb: "execute_agent".to_string(),
        payload: Some(format!("{{\"request\":{{\"command\":\"{command_id}\"}}}}")),
        idempotent: false,
        priority: 0,
        expires_in_secs: ttl,
    }
}

/// Enqueue `command_id` with a freshly sealed grant over `bundle`; returns the
/// reference the command would carry and whether the grant was installed.
async fn enqueue(
    db: &Database,
    executor: &str,
    command_id: &str,
    bundle: &[u8],
) -> (String, CredentialGrantInstall) {
    let sealed = seal_credential_grant(
        &key(),
        &GrantBinding {
            org_id: ORG,
            executor_id: executor,
            command_id,
        },
        bundle,
    )
    .expect("seal");
    let installed = CommandStore::new(db.pool())
        .enqueue_with_credential_grant(
            &command(executor, command_id, Some(3_600)),
            &NewCredentialGrant {
                secret_sha256: &sealed.secret_sha256,
                sealed_bundle: &sealed.sealed_bundle,
            },
        )
        .await
        .expect("enqueue a credentialed command");
    (sealed.reference, installed)
}

async fn claim(db: &Database, executor: &str, command_id: &str) {
    let claimed = CommandStore::new(db.pool())
        .claim_next_for("gateway-1", &[OwnedExecutor::in_org(executor, ORG)], 60)
        .await
        .expect("claim")
        .expect("a command is due");
    assert_eq!(
        claimed.command_id, command_id,
        "claimed the scenario's command"
    );
}

async fn redeem(
    db: &Database,
    org_id: &str,
    executor_id: &str,
    command_id: &str,
    reference: &str,
) -> Result<Vec<u8>, CredentialRedemptionError> {
    ExecutorCredentialGrantStore::new(db.pool())
        .redeem(
            &key(),
            &GrantBinding {
                org_id,
                executor_id,
                command_id,
            },
            reference,
        )
        .await
}

fn refused(result: &Result<Vec<u8>, CredentialRedemptionError>) -> bool {
    matches!(
        result,
        Err(CredentialRedemptionError::NotRedeemable | CredentialRedemptionError::Malformed)
    )
}

async fn scenario(log: &mut TestLog, db: &Database, backend: &str) {
    let run = uuid::Uuid::new_v4().simple().to_string();
    let id = |name: &str| format!("{backend}-{name}-{run}");
    // An executor of this run only: a shared PostgreSQL database keeps other
    // runs' commands, which a claim must never pick up.
    let executor_id = format!("executor-{run}");
    let executor = executor_id.as_str();

    // Delivered and redeemed once, by its own executor only.
    let delivered = id("delivered");
    let (reference, installed) = enqueue(db, executor, &delivered, b"bundle-1").await;
    assert_eq!(installed, CredentialGrantInstall::Installed);
    assert!(
        refused(&redeem(db, ORG, executor, &delivered, &reference).await),
        "{backend}: a command not yet delivered redeemed"
    );
    claim(db, executor, &delivered).await;
    for (what, org, as_executor, command_id, presented) in [
        (
            "another executor",
            ORG,
            OTHER_EXECUTOR,
            delivered.as_str(),
            reference.clone(),
        ),
        (
            "another organization",
            OTHER_ORG,
            executor,
            delivered.as_str(),
            reference.clone(),
        ),
        (
            "another command",
            ORG,
            executor,
            "no-such-command",
            reference.clone(),
        ),
        (
            "a tampered reference",
            ORG,
            executor,
            delivered.as_str(),
            format!("{reference}x"),
        ),
        (
            "a foreign reference",
            ORG,
            executor,
            delivered.as_str(),
            "ahcr1.AAAA".to_string(),
        ),
    ] {
        let result = redeem(db, org, as_executor, command_id, &presented).await;
        log.record(format!("{backend}: {what} -> {result:?}"));
        assert!(refused(&result), "{backend}: {what} redeemed the grant");
    }
    // A gateway with another key opens nothing and spends nothing.
    let wrong_key = ExecutorCredentialGrantStore::new(db.pool())
        .redeem(
            &ExecutorCredentialKey::from_bytes(&[0x43; 32]).expect("key"),
            &GrantBinding {
                org_id: ORG,
                executor_id: executor,
                command_id: &delivered,
            },
            &reference,
        )
        .await;
    assert!(
        matches!(wrong_key, Err(CredentialRedemptionError::Unseal)),
        "{backend}: {wrong_key:?}"
    );
    assert_eq!(
        redeem(db, ORG, executor, &delivered, &reference).await.expect("redeem"),
        b"bundle-1",
        "{backend}: the command's own executor redeems after every refusal"
    );
    assert!(
        refused(&redeem(db, ORG, executor, &delivered, &reference).await),
        "{backend}: a replay redeemed again"
    );
    assert!(
        !ExecutorCredentialGrantStore::new(db.pool()).is_live(&delivered).await.unwrap(),
        "{backend}: a redeemed grant is still live"
    );

    // Recovered while queued: payload and grant replaced together; the stale
    // reference is dead. Recovered once delivered: both kept.
    let recovered = id("recovered");
    let (stale, _) = enqueue(db, executor, &recovered, b"stale").await;
    let (fresh, installed) = enqueue(db, executor, &recovered, b"fresh").await;
    assert_eq!(installed, CredentialGrantInstall::Installed);
    claim(db, executor, &recovered).await;
    let (late, kept) = enqueue(db, executor, &recovered, b"late").await;
    assert_eq!(
        kept,
        CredentialGrantInstall::Kept,
        "{backend}: a delivered command was rewritten"
    );
    assert!(refused(
        &redeem(db, ORG, executor, &recovered, &stale).await
    ));
    assert!(refused(&redeem(db, ORG, executor, &recovered, &late).await));
    assert_eq!(
        redeem(db, ORG, executor, &recovered, &fresh)
            .await
            .expect("redeem the installed grant"),
        b"fresh"
    );

    // Finished before its executor redeemed: nothing to redeem.
    let finished = id("finished");
    let (finished_reference, _) = enqueue(db, executor, &finished, b"finished").await;
    claim(db, executor, &finished).await;
    CommandStore::new(db.pool())
        .mark_succeeded(&finished, Some("{}"), "gateway-1")
        .await
        .expect("finish the command");
    assert!(refused(
        &redeem(db, ORG, executor, &finished, &finished_reference).await
    ));

    // Past its TTL: nothing to redeem.
    let expired = id("expired");
    let (expired_reference, _) = enqueue(db, executor, &expired, b"expired").await;
    claim(db, executor, &expired).await;
    for table in ["commands", "executor_credential_grants"] {
        let sql = if db.backend() == ah_local_db::DatabaseBackend::Postgres {
            format!("UPDATE {table} SET expires_at = $1 WHERE command_id = $2")
        } else {
            format!("UPDATE {table} SET expires_at = ? WHERE command_id = ?")
        };
        sqlx::query(&sql)
            .bind("2000-01-01T00:00:00.000Z")
            .bind(&expired)
            .execute(db.pool())
            .await
            .expect("expire the command");
    }
    assert!(refused(
        &redeem(db, ORG, executor, &expired, &expired_reference).await
    ));

    // Revoked when its command finishes.
    assert!(ExecutorCredentialGrantStore::new(db.pool()).revoke(&finished).await.unwrap());
    assert!(!ExecutorCredentialGrantStore::new(db.pool()).revoke(&finished).await.unwrap());

    // A credentialed command must expire.
    let sealed = seal_credential_grant(
        &key(),
        &GrantBinding {
            org_id: ORG,
            executor_id: executor,
            command_id: "never",
        },
        b"x",
    )
    .expect("seal");
    assert!(
        CommandStore::new(db.pool())
            .enqueue_with_credential_grant(
                &command(executor, &id("never"), None),
                &NewCredentialGrant {
                    secret_sha256: &sealed.secret_sha256,
                    sealed_bundle: &sealed.sealed_bundle,
                },
            )
            .await
            .is_err(),
        "{backend}: a credentialed command without an expiry was enqueued"
    );
    log.record(format!("{backend}: every scenario held"));
}

/// A grant is redeemed once, only by its command's own executor and
/// organization, only while the command is in flight and unexpired; a
/// recovered dispatch replaces it only while the command waits for delivery;
/// a gateway with the wrong key opens and spends nothing.
#[tokio::test]
async fn a_credential_grant_is_redeemed_once_by_its_own_executor_while_its_command_is_in_flight() {
    let mut log = TestLog::new("executor_credential_grants");
    let sqlite = Database::open_in_memory().await.expect("open SQLite");
    scenario(&mut log, &sqlite, "sqlite").await;
    let postgres = open_postgres().await;
    scenario(&mut log, &postgres, "postgres").await;
}
