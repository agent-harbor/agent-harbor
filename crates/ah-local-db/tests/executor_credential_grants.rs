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

/// How many redemptions of one reference race in
/// [`concurrent_redemptions_of_one_reference_release_it_exactly_once`].
const RACING_REDEMPTIONS: usize = 16;

/// The lock that lines the racers of [`race_redemptions`] up on the burn:
/// held by a connection outside the racers' pool until they all wait on it.
enum RaceGate {
    /// PostgreSQL: the grant's row lock (`SELECT ... FOR UPDATE`). Every
    /// racer reads the grant unburned (a plain read does not wait for a row
    /// lock) and then waits on the lock with its burn, so all of them have
    /// passed the read when the first burn commits.
    Postgres(Box<sqlx::PgConnection>),
    /// SQLite: the database's writer lock (`BEGIN IMMEDIATE`). A write-first
    /// redemption waits for it before it reads anything.
    Sqlite(sqlx::pool::PoolConnection<sqlx::Any>),
}

impl RaceGate {
    async fn close(db: &Database, command_id: &str) -> Self {
        if db.backend() == ah_local_db::DatabaseBackend::Postgres {
            use sqlx::Connection as _;
            let url = std::env::var("DATABASE_URL").expect("DATABASE_URL");
            let mut connection =
                sqlx::PgConnection::connect(&url).await.expect("connect the race gate");
            sqlx::query("BEGIN").execute(&mut connection).await.expect("begin the gate");
            sqlx::query(
                "SELECT command_id FROM executor_credential_grants WHERE command_id = $1                  FOR UPDATE",
            )
            .bind(command_id)
            .fetch_one(&mut connection)
            .await
            .expect("lock the grant's row");
            RaceGate::Postgres(Box::new(connection))
        } else {
            let mut connection = db.pool().acquire().await.expect("acquire the race gate");
            sqlx::query("BEGIN IMMEDIATE")
                .execute(&mut *connection)
                .await
                .expect("take the SQLite writer lock");
            RaceGate::Sqlite(connection)
        }
    }

    /// Wait until `waiting` racers wait on the PostgreSQL row lock (bounded),
    /// then open the gate.
    async fn open(self, waiting: usize) -> String {
        match self {
            RaceGate::Postgres(mut connection) => {
                use sqlx::Connection as _;
                let url = std::env::var("DATABASE_URL").expect("DATABASE_URL");
                let mut observer =
                    sqlx::PgConnection::connect(&url).await.expect("connect the observer");
                let until = tokio::time::Instant::now() + std::time::Duration::from_secs(20);
                let mut blocked = 0i64;
                while tokio::time::Instant::now() < until {
                    blocked = sqlx::query_scalar(
                        "SELECT count(*) FROM pg_catalog.pg_stat_activity                          WHERE wait_event_type = 'Lock'                            AND query LIKE 'UPDATE executor_credential_grants%'",
                    )
                    .fetch_one(&mut observer)
                    .await
                    .expect("count the racers waiting on the burn");
                    if blocked >= waiting as i64 {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
                sqlx::query("COMMIT").execute(&mut *connection).await.expect("open the gate");
                observer.close().await.ok();
                format!("{blocked} racers waited on the burn")
            }
            RaceGate::Sqlite(mut connection) => {
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                sqlx::query("COMMIT").execute(&mut *connection).await.expect("open the gate");
                "the racers waited for the writer lock".to_string()
            }
        }
    }
}

/// Race [`RACING_REDEMPTIONS`] redemptions of one claimed command's reference
/// on `db`, lined up on the burn ([`RaceGate`]); returns how many released the
/// bundle.
async fn race_redemptions(
    log: &mut TestLog,
    db: &Database,
    backend: &str,
    pool_size: usize,
) -> usize {
    let run = uuid::Uuid::new_v4().simple().to_string();
    let executor = format!("executor-race-{run}");
    let command_id = format!("{backend}-race-{run}");
    let (reference, _) = enqueue(db, &executor, &command_id, b"raced-bundle").await;
    claim(db, &executor, &command_id).await;
    let gate = RaceGate::close(db, &command_id).await;
    let mut racers = tokio::task::JoinSet::new();
    for _ in 0..RACING_REDEMPTIONS {
        let pool = db.pool().clone();
        let (executor, command_id, reference) =
            (executor.clone(), command_id.clone(), reference.clone());
        racers.spawn(async move {
            ExecutorCredentialGrantStore::new(&pool)
                .redeem(
                    &key(),
                    &GrantBinding {
                        org_id: ORG,
                        executor_id: &executor,
                        command_id: &command_id,
                    },
                    &reference,
                )
                .await
        });
    }
    let opened = gate.open(pool_size.min(RACING_REDEMPTIONS)).await;
    log.record(format!("{backend}: {opened}"));
    let mut released = 0;
    while let Some(outcome) = racers.join_next().await {
        let outcome = outcome.expect("a racing redemption panicked");
        log.record(format!("{backend}: racing redemption -> {outcome:?}"));
        match outcome {
            Ok(bundle) => {
                assert_eq!(
                    bundle, b"raced-bundle",
                    "{backend}: released another bundle"
                );
                released += 1;
            }
            // A loser either matches nothing once the winner's burn commits,
            // or (SQLite) is refused by the database while the winner holds the
            // writer lock; either way it releases nothing.
            Err(CredentialRedemptionError::NotRedeemable | CredentialRedemptionError::Db(_)) => {}
            Err(other) => panic!("{backend}: unexpected refusal {other:?}"),
        }
    }
    assert!(
        !ExecutorCredentialGrantStore::new(db.pool()).is_live(&command_id).await.unwrap(),
        "{backend}: the raced grant is still live"
    );
    released
}

/// Concurrent redemptions of one reference, on PostgreSQL and on a
/// file-backed multi-connection SQLite database, release the credentials
/// exactly once. On PostgreSQL the racers are lined up so that every one of
/// them has read the grant unburned before the first burn commits: only the
/// burn's own condition keeps the others from releasing it too. On SQLite the
/// write-first redemptions run one after another behind the writer lock.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_redemptions_of_one_reference_release_it_exactly_once() {
    let mut log = TestLog::new("executor_credential_grants_race");
    let temp = tempfile::tempdir().expect("create SQLite test directory");
    let sqlite = Database::open(
        &format!("sqlite:{}", temp.path().join("grants.db").display()),
        &PoolConfig {
            min_connections: 1,
            max_connections: 8,
            ..PoolConfig::default()
        },
    )
    .await
    .expect("open file-backed SQLite");
    let postgres = open_postgres().await;
    // The SQLite pool keeps one connection for the gate.
    let sqlite_released = race_redemptions(&mut log, &sqlite, "sqlite", 7).await;
    let postgres_released = race_redemptions(&mut log, &postgres, "postgres", 4).await;
    log.record(format!(
        "released: sqlite={sqlite_released} postgres={postgres_released}"
    ));
    assert_eq!(
        (sqlite_released, postgres_released),
        (1, 1),
        "a reference raced by {RACING_REDEMPTIONS} redemptions must release exactly once"
    );
}

/// A redemption on SQLite takes the writer lock with its first statement
/// (`specs/State-Persistence.md`, "A transaction that will write must write
/// first"), so a concurrent writer that commits while it waits delays it
/// instead of failing it. A redemption that read the grant first would hold a
/// read snapshot the concurrent commit invalidates, and its burn would fail
/// at once with `SQLITE_BUSY`, refusing the command's own executor.
#[tokio::test]
async fn a_redemption_waits_for_a_concurrent_sqlite_writer() {
    let mut log = TestLog::new("executor_credential_grants_sqlite_writer");
    let temp = tempfile::tempdir().expect("create SQLite test directory");
    let db = Database::open(
        &format!("sqlite:{}", temp.path().join("grants.db").display()),
        &PoolConfig {
            min_connections: 1,
            max_connections: 2,
            ..PoolConfig::default()
        },
    )
    .await
    .expect("open file-backed SQLite");
    let executor = "executor-writer";
    let command_id = "sqlite-writer-command";
    let (reference, _) = enqueue(&db, executor, command_id, b"waited-bundle").await;
    claim(&db, executor, command_id).await;

    let mut blocker = db.pool().acquire().await.expect("acquire writer connection");
    sqlx::query("BEGIN IMMEDIATE")
        .execute(&mut *blocker)
        .await
        .expect("acquire SQLite writer lock");
    sqlx::query("UPDATE commands SET priority = priority WHERE command_id = ?")
        .bind(command_id)
        .execute(&mut *blocker)
        .await
        .expect("stage a concurrent write");
    let redemption = redeem(&db, ORG, executor, command_id, &reference);
    let release_writer = async {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        sqlx::query("COMMIT")
            .execute(&mut *blocker)
            .await
            .expect("commit concurrent writer");
    };
    let (redeemed, ()) = tokio::join!(redemption, release_writer);
    drop(blocker);
    log.record(format!(
        "redemption beside a concurrent writer -> {redeemed:?}"
    ));
    assert_eq!(
        redeemed.unwrap_or_else(|error| panic!(
            "a write-first redemption must wait for the active writer: {error}"
        )),
        b"waited-bundle"
    );
}
